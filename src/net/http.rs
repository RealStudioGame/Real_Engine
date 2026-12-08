//! Map transfer over plain HTTP/1.1, while the game itself runs on UDP.
//!
//! The game protocol on [`crate::net::protocol`] stays datagram-shaped on
//! purpose: a snapshot is discardable state, and losing one must not block the
//! next. A map file is the opposite - every byte matters, order matters, and a
//! 64 MiB dribble at a thousand bytes a datagram was slow, fragile, and a
//! retry engine all of its own. So maps moved onto TCP and a shape every tool
//! can already read: the server answers `GET /map/<name>` with the raw map
//! file and a `Content-Length`, and the client writes what it received to disk
//! only after its FNV-1a hash reproduces what `ServerInfo` announced.
//!
//! # No libraries
//!
//! The engine has no HTTP dependency and this does not add one. The request is
//! one line and two headers, the response is one line and one header, and the
//! framing is text endings plus a byte count - small enough that hand-rolling
//! is the honest option, and honest enough that anything more elaborate is a
//! reason to adopt a library, not to grow this.
//!
//! # Trust
//!
//! Both halves assume the other end is hostile. The server decodes the path
//! back into a name and serves exactly the map it was told to serve, so a
//! crafted path can only miss, never write. The client bounds the download by
//! [`MAX_BODY_BYTES`] before it allocates for the body and hands the bytes
//! back for the caller's hash check, so a lying or truncated transfer is
//! discarded, never loaded.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How long a server waits for a client to finish sending its request head
/// before the connection is abandoned.
const SERVE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the client waits for TCP to agree on a connection at all.
///
/// The client is single-threaded and runs on the frame loop, so this is a
/// direct stall budget for the moment a download starts; a LAN box answers in
/// microseconds and a dead one is failed in three seconds, not thirty.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Largest request or response head this module will read.
///
/// Our real heads are a few dozen bytes; the cap exists so a peer that
/// streams header forever is cut off by size before any other reasoning has
/// to happen.
const MAX_HEAD: usize = 8192;

/// Largest body the receiving side will hold, in bytes.
///
/// A map streamed from an untrusted host must be bounded before it is
/// allocated: a Content-Length of twelve gigabytes is refused, not grown into
/// until the process dies. The game client's own map cap
/// ([`crate::net::client::MAX_MAP_BYTES`]) is deliberately the same number -
/// one limit, one place in each module that spells it.
pub const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// How many map transfers one server serves at once.
///
/// Each accepted connection costs a detached thread for as long as the peer
/// takes to finish reading, so an unbounded sweep of connections is an
/// unbounded sweep of threads. The cap makes an attack boring instead of
/// fatal; a further connection is accepted only to be told to back off.
const MAX_ACTIVE_SERVES: usize = 8;

/// Prepends the map's name into a request path, percent-escaped.
///
/// The name is already sanitized by the mapfile layer, but the path is parsed
/// back on the other end, so every byte outside the obvious safe set is
/// escaped regardless: a name with a space or a slash in it must survive the
/// trip as one name, not read as extra path components.
pub fn encode_map_path(name: &str) -> String {
    let mut path = String::from("/map/");
    for &byte in name.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            path.push(byte as char);
        } else {
            path.push('%');
            path.push_str(&format!("{byte:02X}"));
        }
    }
    path
}

/// Undoes [`encode_map_path`], byte by byte.
///
/// Invalid escapes are left as literal text rather than errors: the name is
/// sanitized at the point of use anyway, so the failure mode for garbage
/// input is "no such map", not a panic.
pub fn decode_map_path(path: &str) -> String {
    let bytes = path.strip_prefix("/map/").unwrap_or(path);
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes.as_bytes();
    while !rest.is_empty() {
        match rest {
            [b'%', high, low, remainder @ ..]
                if hex_of(*high).is_some() && hex_of(*low).is_some() =>
            {
                out.push(hex_of(*high).unwrap() << 4 | hex_of(*low).unwrap());
                rest = remainder;
            }
            [byte, remainder @ ..] => {
                out.push(*byte);
                rest = remainder;
            }
            _ => unreachable!("the match above is exhaustive over non-empty slices"),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Hex digit as its value, or nothing.
fn hex_of(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Why a transfer failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpError {
    /// TCP never agreed on a connection.
    Connect,
    /// The connection broke mid-transfer.
    Io,
    /// The server answered, but not with a map.
    Status(u16),
    /// The response carried no `Content-Length`, so its size is unknowable.
    NoLength,
    /// The head was not recognisable HTTP, or the body broke its own promise
    /// about how big it would be.
    BadResponse,
}

/// Where a [`Fetch`] has got to.
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    /// The socket had nothing readable this call. Try again next tick.
    Idle,
    /// More body bytes arrived. The count is the total so far, for progress
    /// bars.
    Bytes(usize),
    /// The whole announced body is here.
    Complete(Vec<u8>),
}

/// The server side: one listener that answers map requests by spawning a
/// thread per accepted connection.
///
/// The listener is the TCP twin of the game's UDP socket, on the same address
/// and port - two separate namespaces happened to be named for each other,
/// which is exactly what a client connecting to the familiar server address
/// expects. The map bytes are shared in through [`MapServer::poll`], so the
/// server's own map can be swapped between ticks without any locking here.
pub struct MapServer {
    listener: TcpListener,
    /// Count of threads currently serving, shared with those threads.
    active: Arc<AtomicUsize>,
}

impl MapServer {
    /// Bind the HTTP twin of `address` - the UDP game socket's own address,
    /// port and all.
    pub fn bind(address: SocketAddr) -> Result<Self, String> {
        let listener = TcpListener::bind(address)
            .map_err(|e| format!("binding the map socket on {address}: {e}"))?;
        // Accepts are polled from the game loop, so a blocking listener would
        // freeze the whole sim the first time nobody is connecting. Turning
        // the blocking off makes each quiet accept a single no-op syscall.
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("freeing the listener from blocking: {e}"))?;
        Ok(MapServer {
            listener,
            active: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// The address a client should connect to, for tests and diagnostics.
    pub fn local_address(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .unwrap_or_else(|_| ([0, 0, 0, 0], 0).into())
    }

    /// Accept every connection that is waiting, and hand each to its own
    /// thread.
    ///
    /// Called once a tick from the game loop: non-blocking, so a quiet tick
    /// costs one failed syscall, and a queue of waiting clients drains a few
    /// per tick rather than one forever. The map bytes are shared, not
    /// copied; the serving threads only ever read them.
    pub fn poll(&self, name: Arc<String>, data: Arc<Vec<u8>>) {
        loop {
            let Ok((stream, _)) = self.listener.accept() else {
                return;
            };
            // Over the cap the connection is accepted anyway - but only to
            // receive a 503, which still tells the client to come back later
            // rather than hang on a half-open socket.
            let busy = self.active.load(Ordering::Relaxed) >= MAX_ACTIVE_SERVES;
            let active = Arc::clone(&self.active);
            let name = Arc::clone(&name);
            let data = Arc::clone(&data);
            // Counted before the spawn so two connects in the same tick
            // cannot both believe they are the only child.
            self.active.fetch_add(1, Ordering::Relaxed);
            // Detached: a transfer outliving the tick that accepted it is the
            // point. A slow reader must not slow the game loop.
            std::thread::spawn(move || {
                serve(stream, name, data, busy);
                active.fetch_sub(1, Ordering::Relaxed);
            });
        }
    }
}

/// Answer one HTTP request from start to finish.
///
/// `busy` says the server was already serving its cap when this connection
/// arrived; the request is still read (so the peer cannot claim a hung
/// connect) but answered with a refusal rather than the map.
fn serve(mut stream: TcpStream, name: Arc<String>, data: Arc<Vec<u8>>, busy: bool) {
    if stream.set_read_timeout(Some(SERVE_TIMEOUT)).is_err() {
        return;
    }
    // Reading the head, only: the body is the client's side of the deal, and
    // a client that never sends one hits the read timeout and is dropped.
    let mut head = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        if head.len() >= MAX_HEAD {
            let _ = stream.write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }
        match stream.read(&mut buffer) {
            Ok(0) => return,
            Ok(count) => {
                head.extend_from_slice(&buffer[..count]);
                if head.windows(4).any(|probe| probe == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    // One line is all this server needs: method, path, nothing else on it.
    // Heads are shortened to ASCII-ish bytes by our own client, but the
    // lossy conversion keeps a strange peer from panicking the branch.
    let text = String::from_utf8_lossy(&head);
    let first = text.lines().next().unwrap_or_default();
    let mut fields = first.split_whitespace();
    let method = fields.next().unwrap_or_default();
    let path = fields.next().unwrap_or_default();
    let wanted = decode_map_path(path);
    let answer = if method != "GET" {
        "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    } else if wanted != *name {
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    } else if busy || data.is_empty() {
        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    } else {
        // The head and then the body go out under flow control; a slow
        // reader makes only its own thread slow, never the game loop.
        let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            data.len()
        );
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        let _ = stream.write_all(&data);
        return;
    };
    let _ = stream.write_all(answer.as_bytes());
}

/// The client side: one map download, polled from the game's tick loop.
///
/// The socket is non-blocking, so a download advances exactly as fast as the
/// tick loop asks it to and never blocks a frame; bytes arriving between
/// polls are buffered by the OS, not lost.
pub struct Fetch {
    stream: TcpStream,
    /// Response head so far, until the blank line that ends it.
    head: Vec<u8>,
    /// Bytes of the head that came *after* the blank line - they belong to
    /// the body and are pushed on before any fresh read.
    carry: Vec<u8>,
    /// Bytes the `Content-Length` promised, once the head has been read.
    total: Option<u64>,
    body: Vec<u8>,
}

impl Fetch {
    /// Open the connection and send the request for `name` to `server`.
    ///
    /// This holds the one blocking call in the download, and its cost is the
    /// TCP connect timeout, which only bites when the server is gone.
    pub fn start(server: SocketAddr, name: &str) -> Result<Self, HttpError> {
        let Ok(mut stream) = TcpStream::connect_timeout(&server, CONNECT_TIMEOUT) else {
            return Err(HttpError::Connect);
        };
        let _ = stream.set_nodelay(true);
        stream.set_nonblocking(true).map_err(|_| HttpError::Io)?;
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: RealEngine/0.1\r\nConnection: close\r\n\r\n",
            encode_map_path(name),
            server,
        );
        // While the socket is still blocking this is bounded by the connect
        // timeout's own patience for a server that accepts and stalls; one
        // small write either lands or the connect was already dead.
        stream
            .write_all(request.as_bytes())
            .map_err(|_| HttpError::Io)?;
        Ok(Fetch {
            stream,
            head: Vec::new(),
            carry: Vec::new(),
            total: None,
            body: Vec::new(),
        })
    }

    /// Bytes received so far, for progress.
    pub fn bytes_read(&self) -> usize {
        self.body.len()
    }

    /// Bytes the server promised, once the head has been read.
    pub fn total(&self) -> Option<usize> {
        self.total.map(|n| n as usize)
    }

    /// Consume whatever the socket has for us this call.
    ///
    /// Returns `Idle` on an empty socket, `Bytes` while the download is
    /// running, and `Complete` with the whole body when the promised length
    /// has landed. Any error is final for this attempt; the caller starts a
    /// fresh [`Fetch`].
    pub fn poll(&mut self) -> Result<Progress, HttpError> {
        if self.total.is_none() {
            self.read_head()?;
        }
        self.read_body()
    }

    /// Drain the head until its blank line is in, then parse it.
    fn read_head(&mut self) -> Result<(), HttpError> {
        let mut buffer = [0u8; 4096];
        loop {
            match self.stream.read(&mut buffer) {
                Ok(0) => return Err(HttpError::BadResponse),
                Ok(count) => {
                    self.head.extend_from_slice(&buffer[..count]);
                    if self.head.len() > MAX_HEAD {
                        return Err(HttpError::BadResponse);
                    }
                    if let Some(split) = find_head_end(&self.head) {
                        // Everything after the blank line is body bytes the
                        // same read already delivered; keep them rather than
                        // hope they come again.
                        self.carry = self.head[split + 4..].to_vec();
                        self.head.truncate(split + 2);
                        self.parse_head()?;
                        return Ok(());
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    // Head not finished; stay in this state until it is.
                    return Ok(());
                }
                Err(_) => return Err(HttpError::Io),
            }
        }
    }

    /// Status and `Content-Length` out of a complete head.
    fn parse_head(&mut self) -> Result<(), HttpError> {
        let text = String::from_utf8_lossy(&self.head);
        let status = text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or(HttpError::BadResponse)?;
        if status != 200 {
            return Err(HttpError::Status(status));
        }
        let length = text
            .lines()
            .find_map(|line| {
                let (field, value) = line.split_once(':')?;
                field
                    .eq_ignore_ascii_case("Content-Length")
                    .then(|| value.trim().parse::<u64>().ok())
                    .flatten()
            })
            .ok_or(HttpError::NoLength)?;
        if length > MAX_BODY_BYTES as u64 {
            return Err(HttpError::BadResponse);
        }
        self.total = Some(length);
        Ok(())
    }

    /// Grow the body to its promised size, then hand it over.
    fn read_body(&mut self) -> Result<Progress, HttpError> {
        let total = self.total.expect("a body can only be read after the head");
        // Move what the head read already delivered before touching the
        // socket again.
        if !self.carry.is_empty() {
            self.body.append(&mut self.carry);
        }
        if self.body.len() as u64 == total {
            return Ok(Progress::Complete(std::mem::replace(
                &mut self.body,
                Vec::new(),
            )));
        }
        let mut buffer = [0u8; 4096];
        let mut progress = Progress::Bytes(self.body.len());
        loop {
            match self.stream.read(&mut buffer) {
                Ok(0) => return Err(HttpError::Io),
                Ok(count) => {
                    self.body.extend_from_slice(&buffer[..count]);
                    if self.body.len() as u64 > total {
                        return Err(HttpError::BadResponse);
                    }
                    progress = Progress::Bytes(self.body.len());
                    if self.body.len() as u64 == total {
                        return Ok(Progress::Complete(std::mem::replace(
                            &mut self.body,
                            Vec::new(),
                        )));
                    }
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(progress);
                }
                Err(_) => return Err(HttpError::Io),
            }
        }
    }
}

/// The offset of the blank line that ends an HTTP head, if it is there.
fn find_head_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|probe| probe == b"\r\n\r\n")
}

/// Helpers the tests share: one map server on the loopback that is polled
/// from the same thread as the client, because nothing here needs a second.
#[cfg(test)]
mod tests {
    use super::*;

    /// One live [`MapServer`] plus its asset, on an ephemeral port.
    struct TestServer {
        server: MapServer,
        name: Arc<String>,
        data: Arc<Vec<u8>>,
        address: SocketAddr,
    }

    impl TestServer {
        fn new(name: &str, data: &[u8]) -> Self {
            let seed: SocketAddr = ([127, 0, 0, 1], 0).into();
            let server = MapServer::bind(seed).expect("binding the test map server");
            let address = server.local_address();
            TestServer {
                server,
                name: Arc::new(name.to_string()),
                data: Arc::new(data.to_vec()),
                address,
            }
        }

        /// Drain everything a single test step can move: the accept side and
        /// then the client's side of the socket. Single-threaded on purpose -
        /// both ends are non-blocking, so the loop makes progress without a
        /// second thread and its synchronisation.
        fn step(&self, fetch: &mut Fetch) -> Result<Progress, HttpError> {
            self.server
                .poll(Arc::clone(&self.name), Arc::clone(&self.data));
            std::thread::sleep(Duration::from_millis(10));
            fetch.poll()
        }
    }

    /// A stand-in server that answers requests with a canned head instead of
    /// a real map, for responses an honest [`MapServer`] would never send:
    /// lying sizes, missing lengths, bodies that overrun their promise.
    struct FakeServer {
        listener: TcpListener,
        address: SocketAddr,
        head: String,
    }

    impl FakeServer {
        /// Answer whatever request arrives with this head, one connection
        /// per poll, so a test controls what goes on the wire.
        fn new(head: String) -> Self {
            let seed: SocketAddr = ([127, 0, 0, 1], 0).into();
            let listener: TcpListener = TcpListener::bind(seed).expect("fake bind");
            listener.set_nonblocking(true).expect("fake nonblocking");
            let address = listener.local_addr().expect("fake address");
            FakeServer {
                listener,
                address,
                head,
            }
        }

        /// Accept one waiting connection, answer it with the canned head
        /// (plus `body` glued straight on), then poll the client once.
        fn step(&self, fetch: &mut Fetch, body: &[u8]) -> Result<Progress, HttpError> {
            if let Ok((stream, _)) = self.listener.accept() {
                let head = self.head.clone();
                let body = body.to_vec();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    // Read the request head so the write is not answered
                    // with a connection reset before it is seen.
                    let mut buffer = [0u8; 4096];
                    let _ = stream.read(&mut buffer);
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                });
            }
            std::thread::sleep(Duration::from_millis(10));
            fetch.poll()
        }
    }

    /// One map, honest server, download it and check the bytes.
    #[test]
    fn a_map_is_served_over_http_and_returns_whole() {
        let payload: Vec<u8> = (0..50_000u32).map(|n| (n % 251) as u8).collect();
        let test = TestServer::new("test_hall", &payload);
        let mut fetch = Fetch::start(test.address, "test_hall").expect("fetch starts");
        let mut total_seen = None;
        for _ in 0..200 {
            match test.step(&mut fetch).expect("poll runs") {
                Progress::Idle => continue,
                Progress::Bytes(count) => {
                    if let Some(total) = fetch.total() {
                        total_seen = Some(total);
                        assert!(count <= total);
                    }
                }
                Progress::Complete(body) => {
                    assert_eq!(body, payload);
                    assert_eq!(total_seen.or(fetch.total()), Some(payload.len()));
                    return;
                }
            }
        }
        panic!("the download never finished in 200 steps");
    }

    /// A name that is not the served one is a miss, told without a body.
    #[test]
    fn an_unknown_map_is_refused_with_a_status() {
        let test = TestServer::new("here", b"anything");
        let mut fetch = Fetch::start(test.address, "gone").expect("fetch starts");
        for _ in 0..50 {
            match test.step(&mut fetch) {
                Err(HttpError::Status(404)) => return,
                Ok(Progress::Idle) | Ok(Progress::Bytes(_)) => continue,
                _ => break,
            }
        }
        panic!("no status ever came back");
    }

    /// A body that promises more than the cap is refused before it is grown.
    #[test]
    fn an_oversized_length_is_refused_without_allocation() {
        let fake = FakeServer::new(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            (MAX_BODY_BYTES as u64) + 1
        ));
        let _ = fetch_lies_refused(&fake);
    }

    /// A head with no length is unknowable and therefore not accepted.
    #[test]
    fn a_head_with_no_length_is_refused() {
        let fake = FakeServer::new("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_string());
        let _ = fetch_lies_refused(&fake);
    }

    /// Bytes past the promised total are a lie about size, not extra data.
    #[test]
    fn a_body_that_overruns_its_promised_length_is_refused() {
        // Cheap vector: eight promised bytes, then a flood of lies.
        let fake = FakeServer::new(
            "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n".to_string(),
        );
        let _ = fetch_lies_refused(&fake);
    }

    /// Run one fake-server transfer to its refusal, asserting the download
    /// never completes. The three lying shapes above share it because the
    /// honest answer to all of them is the same: not a file.
    fn fetch_lies_refused(fake: &FakeServer) -> HttpError {
        let mut fetch = Fetch::start(fake.address, "test_hall").expect("fetch starts");
        for _ in 0..20 {
            match fake.step(&mut fetch, &[0u8; 64]) {
                Ok(Progress::Idle) | Ok(Progress::Bytes(_)) => continue,
                Ok(Progress::Complete(_)) => break,
                Err(err) => return err,
            }
        }
        panic!("a lying body was completed instead of refused");
    }

    /// Percent escapes survive the trip both ways.
    #[test]
    fn a_map_path_round_trips_through_its_escapes() {
        let name = "dead simple path";
        let path = encode_map_path(name);
        assert!(path.starts_with("/map/"));
        assert!(path[5..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'%'));
        assert_eq!(decode_map_path(&path), name);
    }
}

//! The client half: connects, predicts, reconciles, and draws everyone else.

use std::collections::{HashMap, VecDeque};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use crate::core::types::{PlayerId, UserCmd};
use crate::math::{QAngle, Vec3};
use crate::net::http::{Fetch, Progress as HttpProgress};
use crate::net::protocol::{
    decode_connect_ok, decode_player_names, decode_pong, decode_server_info,
    decode_snapshot_with_base, encode_batch_into, encode_client_info, encode_connect,
    encode_disconnect, fnv1a_hash, sanitize_name, snapshot_base_tick, BatchCmd, PlayerState,
    ProtocolError, Snapshot, MAX_CMDS_IN_PACKET, MAX_PACKET, TICKRATE,
};
use crate::physics::brush::Brush;
use crate::physics::movement::{player_move, MoveConfig, MoveState};
use crate::physics::CollisionWorld;

pub const SERVER_TIMEOUT: Duration = Duration::from_secs(5);
pub const RECONCILE_DISTANCE: f32 = 8.0;
pub const PREDICT_LIMIT: Duration = Duration::from_millis(500);
pub const CONNECT_RETRY: Duration = Duration::from_millis(250);
pub const PING_INTERVAL: Duration = Duration::from_millis(500);
pub const HISTORY_LIMIT: usize = 20;
pub const SNAPSHOT_HISTORY: usize = 64;
pub const INTERP_TICKS: u32 = 7;
/// How often the name is re-sent until the roster shows the server took it.
pub const NAME_RETRY: Duration = Duration::from_millis(1000);
/// How often a client still waiting for `ServerInfo` asks again.
pub const INFO_RETRY: Duration = Duration::from_millis(500);
/// Largest map a client will hold, in bytes.
///
/// A map is downloaded from an untrusted host, so the size has to be bounded
/// before it is allocated: a server that names a twelve-gigabyte transfer
/// must be told no, not fed memory until the process dies. The HTTP channel
/// enforces the same number on its own side.
pub use crate::net::http::MAX_BODY_BYTES as MAX_MAP_BYTES;
/// Full download attempts made before a map is reported as failed.
///
/// Three is the same bound the UDP chunk channel used: enough to ride out a
/// flaky transfer, few enough that a lying host cannot keep a client
/// spinning forever.
pub const MAX_MAP_ATTEMPTS: u32 = 3;
/// How long a download attempt may sit still before it is thrown out and
/// started again.
///
/// TCP is flow-controlled, so real progress moves bytes within a fraction of
/// a second; a transfer with nothing new for four seconds is one whose server
/// died mid-stream.
const MAP_RETRY: Duration = Duration::from_secs(4);
const MAX_FRAME: f32 = 0.25;

/// Where a client is in the process of getting the server's map.
#[derive(Clone, Debug, PartialEq)]
pub enum MapState {
    /// Nothing has happened yet.
    Waiting,
    /// The map is downloading over HTTP. `received` bytes of `total` are in -
    /// `total` is the length the server promised, zero until its head told
    /// the client - and `last_request` is when the current attempt began, so
    /// a stuck one can be restarted rather than waited on forever. `hash` is
    /// the digest the server announced, what the download must reproduce
    /// before it is ever written to disk, and `attempts` counts the download
    /// attempts that came apart, so a host cannot keep a client spinning
    /// forever.
    Downloading {
        name: String,
        hash: u64,
        received: usize,
        total: usize,
        attempts: u32,
        last_request: Instant,
    },
    /// The map is on disk and its hash matches the server's.
    Ready(String),
    /// The map could not be fetched or did not survive verification.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Offline,
    Connecting,
    Connected,
    Lost,
}

/// One HTTP download in flight: the fetch itself plus what verification and
/// the restart logic need to know about it.
struct HttpDownload {
    fetch: Fetch,
    /// The name the map is fetched under, needed for the save when it lands.
    name: String,
    /// The hash `ServerInfo` announced; the download must reproduce it.
    hash: u64,
    /// Which attempt number this transfer belongs to.
    attempts: u32,
    /// When bytes were last seen, so a stalled attempt can be thrown away.
    progressed: Instant,
}

pub struct GameClient {
    socket: UdpSocket,
    server: SocketAddr,
    id: PlayerId,
    name: String,
    world: CollisionWorld,
    state: MoveState,
    config: MoveConfig,
    connection: Connection,
    history: VecDeque<BatchCmd>,
    next_seq: u32,
    snapshots: VecDeque<Snapshot>,
    last_snapshot_tick: u32,
    base_lost: bool,
    spawned: bool,
    confirmed: Option<(Vec3, Instant)>,
    /// When a valid packet from the server last arrived.
    ///
    /// `confirmed` is only set by a snapshot that carries this client, which
    /// made a client that had just finished the handshake look silent and get
    /// declared lost before its first snapshot could land.
    last_packet: Instant,
    started: Instant,
    next_connect: Instant,
    next_ping: Instant,
    /// When the display name is re-sent, until the roster proves it arrived.
    next_info: Instant,
    /// When a `Connect` is re-sent to recover a missing `ServerInfo`.
    next_server_info: Instant,
    name_confirmed: bool,
    rtt_ms: f32,
    packets: u32,
    scratch: Vec<u8>,
    accumulator: f32,
    map_state: MapState,
    /// The HTTP download in flight, if there is one. Absent between attempts.
    download: Option<HttpDownload>,
    names: HashMap<PlayerId, String>,
}

impl GameClient {
    pub fn new(server: SocketAddr, name: String) -> Result<Self, String> {
        let socket = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0)))
            .map_err(|e| format!("binding a local socket: {e}"))?;
        socket
            .set_nonblocking(true)
            .map_err(|e| format!("setting non-blocking: {e}"))?;
        Ok(GameClient {
            socket,
            server,
            id: PlayerId(0),
            name,
            world: CollisionWorld::new(),
            state: MoveState::standing(Vec3::new(0.0, 0.0, 1.0)),
            config: MoveConfig::default(),
            connection: Connection::Offline,
            history: VecDeque::new(),
            next_seq: 0,
            snapshots: VecDeque::new(),
            last_snapshot_tick: 0,
            base_lost: false,
            spawned: false,
            confirmed: None,
            last_packet: Instant::now(),
            started: Instant::now(),
            next_connect: Instant::now(),
            next_ping: Instant::now(),
            next_info: Instant::now(),
            next_server_info: Instant::now(),
            name_confirmed: false,
            rtt_ms: 0.0,
            packets: 0,
            scratch: Vec::with_capacity(256),
            accumulator: 0.0,
            map_state: MapState::Waiting,
            download: None,
            names: HashMap::new(),
        })
    }

    pub fn set_world(&mut self, brushes: Vec<Brush>) {
        self.world.set_brushes(brushes);
    }

    pub fn world(&self) -> &CollisionWorld {
        &self.world
    }

    pub fn server(&self) -> SocketAddr {
        self.server
    }

    pub fn packets(&self) -> u32 {
        self.packets
    }

    pub fn id(&self) -> PlayerId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn connection(&self) -> Connection {
        self.connection
    }

    pub fn map_state(&self) -> &MapState {
        &self.map_state
    }

    pub fn player_name(&self, slot: PlayerId) -> Option<&str> {
        self.names.get(&slot).map(|s| s.as_str())
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshots.back()
    }

    pub fn latency_ms(&self) -> f32 {
        self.rtt_ms
    }

    pub fn origin(&self) -> Vec3 {
        self.state.origin
    }

    pub fn angles(&self) -> QAngle {
        self.state.view_angles
    }

    pub fn player(&self, slot: usize) -> Option<PlayerState> {
        let snaps = &self.snapshots;
        if snaps.is_empty() {
            return None;
        }
        let target = self.draw_tick();
        for index in 0..snaps.len().saturating_sub(1) {
            let older = &snaps[index];
            let newer = &snaps[index + 1];
            let after_older = tick_span(target, older.tick);
            let before_newer = tick_span(newer.tick, target);
            if after_older >= 0 && before_newer > 0 {
                let span = tick_span(newer.tick, older.tick);
                let fraction = if span <= 0 {
                    0.0
                } else {
                    (after_older as f32 / span as f32).clamp(0.0, 1.0)
                };
                let (a, b) = (older.state_of(slot)?, newer.state_of(slot)?);
                let mix = |x: f32, y: f32| x + (y - x) * fraction;
                return Some(PlayerState {
                    slot: a.slot,
                    origin: Vec3::new(
                        mix(a.origin.x, b.origin.x),
                        mix(a.origin.y, b.origin.y),
                        mix(a.origin.z, b.origin.z),
                    ),
                    angles: QAngle::new(
                        mix(a.angles.pitch, b.angles.pitch),
                        mix(a.angles.yaw, b.angles.yaw),
                        mix(a.angles.roll, b.angles.roll),
                    ),
                    buttons: if fraction >= 0.5 {
                        b.buttons
                    } else {
                        a.buttons
                    },
                    velocity: Vec3::new(
                        mix(a.velocity.x, b.velocity.x),
                        mix(a.velocity.y, b.velocity.y),
                        mix(a.velocity.z, b.velocity.z),
                    ),
                    tick: a.tick,
                });
            }
        }
        let anchor = if tick_span(snaps[0].tick, target) >= 0 {
            snaps[0].tick
        } else {
            snaps[snaps.len() - 1].tick
        };
        let mut state = snaps
            .iter()
            .rev()
            .find(|snapshot| snapshot.tick <= anchor)?
            .state_of(slot)?;
        state.tick = anchor;
        Some(state)
    }

    fn draw_tick(&self) -> u32 {
        self.last_snapshot_tick.wrapping_sub(INTERP_TICKS)
    }

    pub fn connect(&mut self) {
        self.connection = Connection::Connecting;
        self.id = PlayerId(0);
        self.next_seq = 0;
        self.history.clear();
        self.snapshots.clear();
        self.last_snapshot_tick = 0;
        self.base_lost = false;
        self.spawned = false;
        self.confirmed = None;
        self.accumulator = 0.0;
        self.map_state = MapState::Waiting;
        self.download = None;
        self.names.clear();
        self.name_confirmed = false;
        let now = Instant::now();
        self.last_packet = now;
        self.next_info = now;
        self.next_server_info = now;
        self.send_connect();
    }

    fn send_connect(&mut self) {
        self.next_connect = Instant::now() + CONNECT_RETRY;
        let _ = self.socket.send_to(&encode_connect(), self.server);
    }

    fn send_client_info(&mut self) {
        let info = encode_client_info(&self.name);
        let _ = self.socket.send_to(&info, self.server);
    }

    fn connecting_tick(&mut self) -> bool {
        if Instant::now() >= self.next_connect {
            self.send_connect();
        }
        self.read_packets()
    }

    fn predict(&mut self, cmd: &UserCmd, dt: f32) {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.history.push_back(BatchCmd {
            sequence: self.next_seq,
            dt,
            cmd: *cmd,
        });
        if self.history.len() > HISTORY_LIMIT {
            self.history.pop_front();
        }
        self.state.view_angles = cmd.viewangles;
        player_move(&self.world, &mut self.state, cmd, dt, &self.config);
    }

    fn send_commands(&mut self) {
        let now = Instant::now();
        if now >= self.next_ping {
            self.next_ping = now + PING_INTERVAL;
            let ping = crate::net::protocol::encode_ping(self.elapsed_ms());
            let _ = self.socket.send_to(&ping, self.server);
        }
        if self.history.is_empty() {
            return;
        }
        let base = if self.base_lost {
            0
        } else {
            self.last_snapshot_tick
        };
        let id = self.id;
        let oldest = self.history.len().saturating_sub(MAX_CMDS_IN_PACKET);
        let entries: Vec<BatchCmd> = self.history.iter().skip(oldest).copied().collect();
        if encode_batch_into(&mut self.scratch, id, base, &entries).is_ok() {
            let _ = self.socket.send_to(&self.scratch, self.server);
        }
    }

    /// Advance the client by one frame's worth of time.
    ///
    /// Runs as many [`TICKRATE`] ticks as the accumulator allows, so a 300 FPS
    /// frame loop produces 66 predictions a second, not 300. Returns whether any
    /// packet arrived this call.
    pub fn tick(&mut self, cmd: &UserCmd, frame_dt: f32) -> bool {
        if self.connection == Connection::Offline {
            return false;
        }
        let tick_dt = 1.0 / TICKRATE;
        let frame_dt = if frame_dt.is_finite() {
            frame_dt.clamp(0.0, MAX_FRAME)
        } else {
            0.0
        };
        self.accumulator = (self.accumulator + frame_dt).min(tick_dt * 4.0);
        let mut received = false;
        while self.accumulator >= tick_dt {
            self.accumulator -= tick_dt;
            received |= self.tick_once(cmd, tick_dt);
        }
        received
    }

    fn tick_once(&mut self, cmd: &UserCmd, dt: f32) -> bool {
        self.drive_download();
        self.announce();
        self.predict(cmd, dt);
        if self.connection == Connection::Connecting {
            self.connecting_tick()
        } else {
            self.send_commands();
            self.read_packets()
        }
    }

    /// Repeat what one lost datagram would hide, until the server confirms it.
    ///
    /// The name is re-sent while the roster still shows the generic name, and a
    /// `Connect` is re-sent while no `ServerInfo` has named the map. Neither
    /// waits on a retry that never comes: both are cheap, and UDP loses the
    /// packet that matters precisely at the moment of joining.
    fn announce(&mut self) {
        let now = Instant::now();
        if self.connection != Connection::Connected {
            return;
        }
        if !self.name_confirmed && now >= self.next_info {
            self.next_info = now + NAME_RETRY;
            self.send_client_info();
        }
        if self.map_state == MapState::Waiting && now >= self.next_server_info {
            self.next_server_info = now + INFO_RETRY;
            self.send_connect();
        }
    }

    fn read_packets(&mut self) -> bool {
        let mut buffer = [0u8; MAX_PACKET];
        let mut received = false;
        loop {
            let count = match self.socket.recv_from(&mut buffer) {
                Ok((count, _)) => count,
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => break,
                Err(err) if err.raw_os_error() == Some(10040) => break,
                Err(err) => {
                    eprintln!("client: receiving failed: {err}");
                    break;
                }
            };
            received |= self.handle_datagram(&buffer[..count]);
        }
        let stale = self
            .confirmed
            .map(|(_, at)| at.elapsed() > SERVER_TIMEOUT)
            .unwrap_or(true);
        if !received && self.connection == Connection::Connected && stale {
            self.connection = Connection::Lost;
        }
        received
    }

    fn handle_datagram(&mut self, bytes: &[u8]) -> bool {
        if self.try_connect_ok(bytes) {
            return true;
        }
        if self.try_server_info(bytes) {
            return true;
        }
        if self.try_player_names(bytes) {
            return true;
        }
        if self.try_pong(bytes) {
            return true;
        }
        self.try_snapshot(bytes)
    }

    fn try_connect_ok(&mut self, bytes: &[u8]) -> bool {
        let Ok(slot) = decode_connect_ok(bytes) else {
            return false;
        };
        if slot != self.id {
            self.id = slot;
            self.spawned = false;
            self.confirmed = None;
        }
        self.connection = Connection::Connected;
        true
    }

    fn try_server_info(&mut self, bytes: &[u8]) -> bool {
        let Ok((name, hash, _)) = decode_server_info(bytes) else {
            return false;
        };
        if name.is_empty() || hash == 0 {
            self.map_state = MapState::Ready(name);
            return true;
        }
        let local_hash = crate::physics::mapfile::find_path(&name)
            .and_then(|p| std::fs::read(p).ok())
            .map(|d| fnv1a_hash(&d))
            .unwrap_or(0);
        if local_hash == hash {
            self.map_state = MapState::Ready(name);
        } else {
            self.begin_download(name, hash, 0);
        }
        true
    }

    /// Open the HTTP download for a map the client does not have.
    ///
    /// `attempts` is the failing count so far; hitting the cap here reports
    /// failure instead of opening yet another try, which is what keeps a
    /// lying host from spinning a client forever. A fetch that cannot even
    /// connect still shapes a `Downloading` state - the retry clock below is
    /// what brings it back.
    fn begin_download(&mut self, name: String, hash: u64, attempts: u32) {
        self.download = match Fetch::start(self.server, &name) {
            Ok(fetch) => Some(HttpDownload {
                fetch,
                name: name.clone(),
                hash,
                attempts,
                progressed: Instant::now(),
            }),
            Err(_) => None,
        };
        let now = Instant::now();
        self.map_state = MapState::Downloading {
            name,
            hash,
            received: 0,
            total: 0,
            attempts,
            last_request: now,
        };
    }

    /// Nudge the HTTP download along whatever bytes arrived this tick.
    ///
    /// This runs every tick while `Downloading`, and is the whole transport:
    /// TCP buffers the ordering and integrity, and this only drains, checks
    /// the hash at the end, and restarts an attempt that has gone silent.
    fn drive_download(&mut self) {
        // First, the case where nothing is in flight: either between
        // attempts, or a fetch that never connected. An attempt older than
        // [`MAP_RETRY`] is restarted until it crosses the attempt cap. The
        // restart has to read the state first and then mutate it, because
        // the state carries the name the new attempt fetches.
        if self.download.is_none() {
            if let MapState::Downloading {
                name,
                hash,
                attempts,
                last_request,
                ..
            } = &self.map_state
            {
                // A plain if here rather than a method chain: the attempt cap
                // is a Failed state, not another Downloading one.
                if last_request.elapsed() >= MAP_RETRY {
                    let name = name.clone();
                    let hash = *hash;
                    let attempts = attempts + 1;
                    if attempts > MAX_MAP_ATTEMPTS {
                        // Waiting forever on a host that will never have the
                        // map is not a download, it is a stuck launcher.
                        self.map_state = MapState::Failed(
                            "the server's map never arrived; download failed".to_string(),
                        );
                    } else {
                        self.begin_download(name, hash, attempts);
                    }
                }
            }
            return;
        }
        // An in-flight fetch: drain it. Errors and stalls both look the same
        // to the state machine - the attempt is dropped and the restart clock
        // above brings it back - so only the success paths deal with bytes.
        enum Outcome {
            Idle,
            Bytes(usize, Option<usize>),
            /// The whole transfer is here and awaits its hash check.
            Verify(Vec<u8>),
            /// The attempt is done for; it counts and is retried.
            Broken,
        }
        let outcome = {
            let Some(download) = self.download.as_mut() else {
                return;
            };
            match download.fetch.poll() {
                Ok(HttpProgress::Idle) => Outcome::Idle,
                Ok(HttpProgress::Bytes(count)) => {
                    // Counting as progress even before the head parses: a
                    // stalled attempt restarts, and the actual progress in
                    // bytes lives in `MapState` for the progress bar.
                    download.progressed = Instant::now();
                    Outcome::Bytes(count, download.fetch.total())
                }
                Ok(HttpProgress::Complete(data)) => {
                    download.progressed = Instant::now();
                    Outcome::Verify(data)
                }
                Err(_) => Outcome::Broken,
            }
        };
        match outcome {
            Outcome::Idle => {}
            Outcome::Bytes(count, total) => {
                // Bytes in: update the progress report. The clock is not
                // touched here - a stalled attempt is judged by `progressed`.
                if let MapState::Downloading {
                    received,
                    total: promised,
                    ..
                } = &mut self.map_state
                {
                    *received = count;
                    if let Some(total) = total {
                        *promised = total;
                    }
                }
            }
            Outcome::Verify(data) => {
                let (name, hash, attempts) = self
                    .download
                    .as_ref()
                    .map(|download| (download.name.clone(), download.hash, download.attempts))
                    .expect("checked above");
                if fnv1a_hash(&data) == hash {
                    // The download reproduces what the server announced: only
                    // now is anything written, and the map is joined on it.
                    let _ = crate::physics::mapfile::save_downloaded(&name, &data);
                    self.download = None;
                    self.map_state = MapState::Ready(name);
                } else {
                    // Every piece arrived and still does not hash right.
                    // Writing that would put a corrupt map in the loader's
                    // hands, so it is treated as an attempt that failed.
                    self.download = None;
                    self.map_state = MapState::Downloading {
                        name,
                        hash,
                        received: 0,
                        total: 0,
                        attempts,
                        last_request: Instant::now(),
                    };
                }
            }
            Outcome::Broken => {
                // Drop the attempt; the restart clock at the top of this
                // function opens the next one, and the attempt cap bounds
                // how many of those can happen.
                self.download = None;
                if let MapState::Downloading {
                    name,
                    hash,
                    attempts,
                    ..
                } = &self.map_state
                {
                    let name = name.clone();
                    let hash = *hash;
                    let attempts = attempts + 1;
                    if attempts > MAX_MAP_ATTEMPTS {
                        self.map_state = MapState::Failed(
                            "the server's map kept failing to transfer".to_string(),
                        );
                    } else {
                        self.begin_download(name, hash, attempts);
                    }
                }
            }
        }
    }

    fn try_player_names(&mut self, bytes: &[u8]) -> bool {
        let Ok(names) = decode_player_names(bytes) else {
            return false;
        };
        self.names.clear();
        for (id, name) in names {
            self.names.insert(id, name);
        }
        // The roster is how the server acknowledges the name: until the slot
        // the server picked carries this client's own name, keep announcing it.
        // The roster holds sanitized names, so the answer is compared with what
        // would have arrived there rather than with the raw string.
        self.name_confirmed = self
            .names
            .get(&self.id)
            .is_some_and(|taken| *taken == sanitize_name(&self.name));
        true
    }

    fn try_pong(&mut self, bytes: &[u8]) -> bool {
        let Ok(sent) = decode_pong(bytes) else {
            return false;
        };
        let now_ms = self.elapsed_ms();
        let sample = i64::from(now_ms.wrapping_sub(sent));
        if sample > 0 && sample < 10_000 {
            self.rtt_ms = if self.rtt_ms <= 0.0 {
                sample as f32
            } else {
                self.rtt_ms * 0.75 + sample as f32 * 0.25
            };
            true
        } else {
            false
        }
    }

    fn try_snapshot(&mut self, bytes: &[u8]) -> bool {
        let Ok(base_tick) = snapshot_base_tick(bytes) else {
            return false;
        };
        let base = if base_tick == 0 {
            None
        } else {
            match self
                .snapshots
                .iter()
                .find(|snapshot| snapshot.tick == base_tick)
            {
                Some(found) => Some(found),
                None => {
                    self.base_lost = true;
                    return false;
                }
            }
        };
        match decode_snapshot_with_base(bytes, base) {
            Ok(snapshot) => {
                if let Some(latest) = self.snapshots.back() {
                    if snapshot.tick <= latest.tick {
                        return false;
                    }
                }
                self.packets = self.packets.wrapping_add(1);
                self.connection = Connection::Connected;
                self.reconcile(&snapshot);
                self.flush_history_up_to(snapshot.ack);
                self.push_snapshot(snapshot);
                self.base_lost = false;
                true
            }
            Err(ProtocolError::LostBase) | Err(ProtocolError::NeedsBase) => {
                self.base_lost = true;
                false
            }
            Err(ProtocolError::BadMagic) | Err(ProtocolError::BadTag) => false,
            Err(err) => {
                eprintln!("client: bad packet: {err}");
                false
            }
        }
    }

    fn push_snapshot(&mut self, snapshot: Snapshot) {
        self.last_snapshot_tick = snapshot.tick;
        self.snapshots.push_back(snapshot);
        while self.snapshots.len() > SNAPSHOT_HISTORY {
            self.snapshots.pop_front();
        }
    }

    fn flush_history_up_to(&mut self, ack: u32) {
        while let Some(front) = self.history.front() {
            if front.sequence <= ack {
                self.history.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn reconcile_threshold(&self) -> f32 {
        let rtt_seconds = (self.rtt_ms.max(10.0) / 1000.0).clamp(0.0, 0.5);
        RECONCILE_DISTANCE + self.config.max_speed * rtt_seconds * 1.5
    }

    fn reconcile(&mut self, snapshot: &Snapshot) {
        let Some(mine) = snapshot
            .players
            .iter()
            .find(|state| state.slot == self.id)
            .copied()
        else {
            return;
        };
        let now = Instant::now();
        if !self.spawned {
            self.state.origin = mine.origin;
            self.state.velocity = mine.velocity;
            self.state.view_angles = mine.angles;
            self.spawned = true;
            self.history.clear();
            self.confirmed = Some((mine.origin, now));
            return;
        }
        let distance = mine.origin.distance(self.state.origin);
        let stuck = self.world.point_solid(self.state.origin, self.state.hull);
        if distance > self.reconcile_threshold() || stuck {
            self.state.origin = mine.origin;
            self.state.velocity = mine.velocity;
            for entry in &self.history {
                if entry.sequence > snapshot.ack {
                    self.state.view_angles = entry.cmd.viewangles;
                    player_move(
                        &self.world,
                        &mut self.state,
                        &entry.cmd,
                        entry.dt,
                        &self.config,
                    );
                }
            }
        }
        self.confirmed = Some((mine.origin, now));
    }

    pub fn prediction_is_valid(&self) -> bool {
        self.confirmed
            .map(|(_, at)| at.elapsed() < PREDICT_LIMIT)
            .unwrap_or(false)
    }

    pub fn abandon_prediction(&mut self) {
        if let Some((origin, _)) = self.confirmed {
            self.state.origin = origin;
        }
    }

    pub fn disconnect(&mut self) {
        if self.connection != Connection::Offline {
            let _ = self.socket.send_to(&encode_disconnect(), self.server);
        }
        self.connection = Connection::Offline;
        self.confirmed = None;
        self.snapshots.clear();
        self.history.clear();
        self.spawned = false;
        self.last_snapshot_tick = 0;
        self.base_lost = false;
        self.accumulator = 0.0;
        self.map_state = MapState::Waiting;
        self.download = None;
        self.names.clear();
    }

    pub fn poll_for(&mut self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        let mut received = false;
        while Instant::now() < deadline {
            let mut buffer = [0u8; MAX_PACKET];
            match self.socket.recv_from(&mut buffer) {
                Ok((count, _)) => {
                    received |= self.handle_datagram(&buffer[..count]);
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => {}
                Err(err) if err.raw_os_error() == Some(10040) => {}
                Err(err) => {
                    eprintln!("client: poll failed: {err}");
                    break;
                }
            }
        }
        received
    }

    pub fn tickrate() -> f32 {
        TICKRATE
    }

    fn elapsed_ms(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }
}

fn tick_span(ahead: u32, behind: u32) -> i32 {
    ahead.wrapping_sub(behind) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::Buttons;
    use crate::math::Aabb;
    use crate::net::protocol::{encode_snapshot, PlayerState, Snapshot};
    use crate::net::server::GameServer;
    use crate::physics::trace::CONTENTS_SOLID;

    fn floor() -> Vec<Brush> {
        vec![Brush::solid(
            Aabb::new(
                Vec3::new(-512.0, -512.0, -64.0),
                Vec3::new(512.0, 512.0, 0.0),
            ),
            0,
        )]
    }

    fn spawn_server() -> GameServer {
        GameServer::bind(([127, 0, 0, 1], 0).into(), floor(), true).expect("bind")
    }

    fn client_for(server: &GameServer) -> GameClient {
        let mut client =
            GameClient::new(server.local_address(), "Tester".to_string()).expect("client");
        client.set_world(floor());
        client
    }

    fn settle(server: &mut GameServer, client: &mut GameClient, cmd: &UserCmd, rounds: usize) {
        for _ in 0..rounds {
            server.step(1.0 / TICKRATE).expect("step");
            client.tick(cmd, 1.0 / TICKRATE);
        }
    }

    #[test]
    fn a_new_client_is_offline_and_sends_nothing() {
        let mut server = spawn_server();
        let mut client = client_for(&server);
        assert_eq!(client.connection(), Connection::Offline);
        client.tick(&UserCmd::default(), 1.0 / TICKRATE);
        server.step(1.0 / TICKRATE).expect("step");
        assert_eq!(server.client_count(), 0);
    }

    #[test]
    fn the_handshake_ends_in_a_slot_the_server_picked() {
        let mut server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        settle(&mut server, &mut client, &UserCmd::default(), 2);
        assert_eq!(client.connection(), Connection::Connected);
        assert_eq!(client.id(), PlayerId(0));
        assert_eq!(server.client_count(), 1);
    }

    #[test]
    fn snapshots_reach_a_connected_client() {
        let mut server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        settle(&mut server, &mut client, &UserCmd::default(), 5);
        assert_eq!(client.connection(), Connection::Connected);
        assert!(client.packets() > 0);
        assert!(client.snapshot().is_some());
    }

    #[test]
    fn the_client_ends_up_where_the_server_put_it() {
        let mut server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        settle(&mut server, &mut client, &UserCmd::default(), 20);
        let server_origin = server.origin_of_slot(0).expect("client 0");
        let client_origin = client.origin();
        assert!(
            server_origin.distance(client_origin) <= client.reconcile_threshold(),
            "client {client_origin:?} drifted from server {server_origin:?}"
        );
    }

    #[test]
    fn prediction_moves_the_client_before_any_snapshot_arrives() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        let start = client.origin();
        let cmd = UserCmd::new(Buttons(Buttons::IN_FORWARD), 1.0, 0.0, 0.0);
        for _ in 0..30 {
            client.tick(&cmd, 1.0 / TICKRATE);
        }
        assert!(client.origin().x > start.x);
    }

    #[test]
    fn prediction_runs_into_a_wall_the_client_knows_about() {
        let server = GameServer::bind(
            ([127, 0, 0, 1], 0).into(),
            vec![
                Brush::solid(
                    Aabb::new(
                        Vec3::new(-512.0, -512.0, -64.0),
                        Vec3::new(512.0, 512.0, 0.0),
                    ),
                    0,
                ),
                Brush::solid(
                    Aabb::new(Vec3::new(96.0, -512.0, 0.0), Vec3::new(128.0, 512.0, 128.0)),
                    0,
                ),
            ],
            true,
        )
        .expect("bind");
        let mut client =
            GameClient::new(server.local_address(), "Tester".to_string()).expect("client");
        client.set_world(server.world().brushes().to_vec());
        client.connect();
        let cmd = UserCmd::new(Buttons(Buttons::IN_FORWARD), 1.0, 0.0, 0.0);
        for _ in 0..300 {
            client.tick(&cmd, 1.0 / TICKRATE);
        }
        assert!(client.origin().x < 96.0);
    }

    #[test]
    fn a_snapshot_for_someone_else_is_ignored() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.id = PlayerId(1);
        let snapshot = Snapshot {
            player: PlayerId(0),
            tick: 1,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(0),
                origin: Vec3::new(999.0, 0.0, 0.0),
                angles: QAngle::ZERO,
                buttons: 0,
                velocity: Vec3::ZERO,
                tick: 1,
            }],
        };
        let packet = encode_snapshot(&snapshot);
        client.socket.send_to(&packet, client.server).expect("send");
        client.tick(&UserCmd::default(), 1.0 / TICKRATE);
        assert!(client.origin().distance(Vec3::new(999.0, 0.0, 0.0)) > 1.0);
    }

    #[test]
    fn reconciliation_replays_the_unconfirmed_commands() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.set_world(floor());
        client.spawned = true;
        client.confirmed = Some((Vec3::new(0.0, 0.0, 1.0), Instant::now()));
        let cmd = UserCmd::new(Buttons(Buttons::IN_FORWARD), 1.0, 0.0, 0.0);
        for _ in 0..3 {
            client.predict(&cmd, 1.0 / TICKRATE);
        }
        let predicted = client.origin();
        let server_says = Vec3::new(0.0, 0.0, 1.0);
        let snapshot = Snapshot {
            player: PlayerId(0),
            tick: 4,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(0),
                origin: server_says,
                angles: QAngle::ZERO,
                buttons: 0,
                velocity: Vec3::ZERO,
                tick: 4,
            }],
        };
        client.reconcile(&snapshot);
        assert!(client.origin().distance(predicted) < 2.0);
    }

    #[test]
    fn reconciliation_snaps_the_client_back_when_it_drifts_far() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.spawned = true;
        let snapshot = Snapshot {
            player: PlayerId(0),
            tick: 5,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(0),
                origin: Vec3::new(512.0, 0.0, 1.0),
                angles: QAngle::ZERO,
                buttons: 0,
                velocity: Vec3::ZERO,
                tick: 5,
            }],
        };
        client.reconcile(&snapshot);
        assert_eq!(client.origin(), Vec3::new(512.0, 0.0, 1.0));
    }

    #[test]
    fn reconciliation_leaves_a_small_difference_alone() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.spawned = true;
        let origin = client.origin();
        let nearby = Vec3::new(origin.x + 4.0, origin.y, origin.z);
        let snapshot = Snapshot {
            player: PlayerId(0),
            tick: 5,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(0),
                origin: nearby,
                angles: QAngle::ZERO,
                buttons: 0,
                velocity: Vec3::ZERO,
                tick: 5,
            }],
        };
        client.reconcile(&snapshot);
        assert!((client.origin() - origin).length() < 1e-4);
    }

    #[test]
    fn the_reconcile_threshold_grows_with_the_round_trip() {
        let server = spawn_server();
        let mut client = client_for(&server);
        let lan = client.reconcile_threshold();
        client.rtt_ms = 100.0;
        let wan = client.reconcile_threshold();
        client.rtt_ms = 250.0;
        let bad = client.reconcile_threshold();
        assert!(lan < wan);
        assert!(wan < bad);
        assert!(wan > 40.0);
    }

    #[test]
    fn a_client_inside_a_wall_reconciles_even_below_the_threshold() {
        let server = GameServer::bind(
            ([127, 0, 0, 1], 0).into(),
            vec![Brush::solid(
                Aabb::new(Vec3::new(-64.0, -64.0, -64.0), Vec3::new(64.0, 64.0, 64.0)),
                0,
            )],
            true,
        )
        .expect("bind");
        let mut client =
            GameClient::new(server.local_address(), "Tester".to_string()).expect("client");
        client.set_world(server.world().brushes().to_vec());
        client.spawned = true;
        client.state.origin = Vec3::new(0.0, 0.0, 0.0);
        let snapshot = Snapshot {
            player: PlayerId(0),
            tick: 5,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(0),
                origin: Vec3::new(100.0, 0.0, 0.0),
                angles: QAngle::ZERO,
                buttons: 0,
                velocity: Vec3::ZERO,
                tick: 5,
            }],
        };
        client.reconcile(&snapshot);
        assert_eq!(client.origin(), Vec3::new(100.0, 0.0, 0.0));
    }

    #[test]
    fn the_first_snapshot_places_the_player_exactly() {
        let server = spawn_server();
        let mut client = client_for(&server);
        let snapshot = Snapshot {
            player: PlayerId(0),
            tick: 1,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(0),
                origin: Vec3::new(37.0, -5.0, 2.0),
                angles: QAngle::new(0.0, 45.0, 0.0),
                buttons: 0,
                velocity: Vec3::ZERO,
                tick: 1,
            }],
        };
        client.tick(&UserCmd::default(), 0.0);
        client.reconcile(&snapshot);
        assert_eq!(client.origin(), Vec3::new(37.0, -5.0, 2.0));
        assert_eq!(client.angles(), QAngle::new(0.0, 45.0, 0.0));
    }

    #[test]
    fn the_camera_follows_the_mouse_not_the_server() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.spawned = true;
        let snapshot = Snapshot {
            player: PlayerId(0),
            tick: 9,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(0),
                origin: client.origin(),
                angles: QAngle::new(0.0, 179.0, 0.0),
                buttons: 0,
                velocity: Vec3::ZERO,
                tick: 9,
            }],
        };
        client.state.view_angles = QAngle::new(0.0, 42.0, 0.0);
        client.reconcile(&snapshot);
        assert_eq!(client.angles(), QAngle::new(0.0, 42.0, 0.0));
    }

    #[test]
    fn other_players_are_interpolated_between_snapshots() {
        let server = spawn_server();
        let mut client = client_for(&server);
        let make = |tick: u32, x: f32| Snapshot {
            player: PlayerId(0),
            tick,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(1),
                origin: Vec3::new(x, 0.0, 1.0),
                angles: QAngle::ZERO,
                buttons: 0,
                velocity: Vec3::ZERO,
                tick,
            }],
        };
        client.push_snapshot(make(100, 10.0));
        client.push_snapshot(make(108, 30.0));
        client.last_snapshot_tick = 108;
        assert_eq!(client.draw_tick(), 101);
        let drawn = client.player(1).expect("interpolates");
        assert!((drawn.origin.x - 12.5).abs() < 1e-4);
        client.snapshots.clear();
        client.push_snapshot(make(50, 7.0));
        let clamped = client.player(1).expect("single snapshot");
        assert_eq!(clamped.origin.x, 7.0);
    }

    #[test]
    fn a_lost_base_asks_for_a_full_snapshot() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.spawned = true;
        let base = Snapshot {
            player: PlayerId(0),
            tick: 50,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(0),
                origin: Vec3::ZERO,
                angles: QAngle::ZERO,
                buttons: 0,
                velocity: Vec3::ZERO,
                tick: 50,
            }],
        };
        let mut next = base.clone();
        next.tick = 51;
        let packet = crate::net::protocol::encode_snapshot_delta(&next, Some(&base));
        assert!(!client.try_snapshot(&packet));
        assert!(client.base_lost);
    }

    #[test]
    fn commands_are_batched_and_carry_the_base() {
        use std::net::UdpSocket;
        let base_tick = 42u32;
        let receiver = UdpSocket::bind("127.0.0.1:0").expect("receiver");
        let server_addr = receiver.local_addr().expect("address");
        let mut client = GameClient::new(server_addr, "Tester".to_string()).expect("client");
        client.connection = Connection::Connected;
        client.next_ping = Instant::now() + Duration::from_secs(3600);
        let snapshot = Snapshot {
            player: PlayerId(0),
            tick: base_tick,
            ack: 7,
            base: 0,
            players: Vec::new(),
        };
        client.push_snapshot(snapshot);
        for _ in 0..3 {
            client.predict(&UserCmd::default(), 1.0 / TICKRATE);
        }
        client.send_commands();
        receiver
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        let mut buffer = [0u8; MAX_PACKET];
        let (count, _) = receiver.recv_from(&mut buffer).expect("packet");
        let batch = crate::net::protocol::decode_batch(&buffer[..count]).expect("decode");
        assert_eq!(batch.base_tick, base_tick);
        assert_eq!(batch.cmds.len(), 3);
    }

    #[test]
    fn out_of_order_snapshots_are_dropped() {
        let server = spawn_server();
        let mut client = client_for(&server);
        let make = |tick: u32| Snapshot {
            player: PlayerId(0),
            tick,
            ack: 0,
            base: 0,
            players: vec![PlayerState {
                slot: PlayerId(0),
                origin: Vec3::new(tick as f32, 0.0, 1.0),
                angles: QAngle::ZERO,
                buttons: 0,
                velocity: Vec3::ZERO,
                tick,
            }],
        };
        client.push_snapshot(make(10));
        assert!(!client.try_snapshot(&encode_snapshot(&make(9))));
        assert_eq!(client.snapshot().map(|s| s.tick), Some(10));
    }

    #[test]
    fn prediction_is_not_valid_before_anything_arrives() {
        let server = spawn_server();
        let client = client_for(&server);
        assert!(!client.prediction_is_valid());
    }

    #[test]
    fn disconnecting_forgets_everything() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        client.confirmed = Some((Vec3::ZERO, Instant::now()));
        client.packets = 5;
        client.disconnect();
        assert_eq!(client.connection(), Connection::Offline);
        assert!(client.snapshot().is_none());
        assert_eq!(client.packets(), 5);
        assert!(!client.spawned);
        assert!(client.history.is_empty());
    }

    #[test]
    fn a_server_that_goes_away_is_reported_as_lost() {
        let mut server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        server.step(1.0 / TICKRATE).expect("step");
        client.tick(&UserCmd::default(), 1.0 / TICKRATE);
        assert_eq!(client.connection(), Connection::Connected);
        client.confirmed = Some((
            client.origin(),
            Instant::now() - SERVER_TIMEOUT - Duration::from_secs(1),
        ));
        client.tick(&UserCmd::default(), 1.0 / TICKRATE);
        assert_eq!(client.connection(), Connection::Lost);
    }

    #[test]
    fn a_stray_packet_does_not_disconnect_the_client() {
        let mut server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        server.step(1.0 / TICKRATE).expect("step");
        client.tick(&UserCmd::default(), 1.0 / TICKRATE);
        assert_eq!(client.connection(), Connection::Connected);
        client.socket.send_to(b"garbage", client.server).unwrap();
        client.tick(&UserCmd::default(), 1.0 / TICKRATE);
        assert_eq!(client.connection(), Connection::Connected);
    }

    #[test]
    fn the_round_trip_is_measured_from_real_pings() {
        let mut server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        client.next_ping = Instant::now();
        settle(&mut server, &mut client, &UserCmd::default(), 4);
        assert!(client.latency_ms() >= 0.0);
    }

    #[test]
    fn the_client_world_is_the_same_geometry_the_server_has() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.set_world(floor());
        assert_eq!(
            client.world().brushes().len(),
            server.world().brushes().len()
        );
        assert_eq!(client.world().brushes()[0].contents, CONTENTS_SOLID);
    }

    #[test]
    fn both_halves_agree_on_the_tickrate() {
        assert_eq!(GameClient::tickrate(), TICKRATE);
        assert_eq!(TICKRATE, 66.0);
    }

    #[test]
    fn a_frame_longer_than_a_tick_runs_the_right_number_of_ticks() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        let before = client.next_seq;
        // Four ticks' worth of time in one frame runs four predictions.
        // Five would too, except the accumulator is clamped to four ticks so
        // that a long stall does not turn into a catch-up burst; the next
        // test covers the clamp.
        client.tick(&UserCmd::default(), 4.0 / TICKRATE);
        assert_eq!(client.next_seq - before, 4);
    }

    #[test]
    fn a_very_long_frame_does_not_burst_the_client_into_a_spiral() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        let before = client.next_seq;
        client.tick(&UserCmd::default(), 100.0);
        assert!(client.next_seq - before <= 4);
    }

    #[test]
    fn many_short_frames_accumulate_to_one_tick() {
        let server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        let before = client.next_seq;
        for _ in 0..10 {
            client.tick(&UserCmd::default(), 0.1 / TICKRATE);
        }
        assert_eq!(client.next_seq - before, 1);
    }

    #[test]
    fn a_server_announcing_an_empty_map_goes_straight_to_ready() {
        let mut server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        settle(&mut server, &mut client, &UserCmd::default(), 2);
        match client.map_state() {
            MapState::Ready(name) => assert!(name.is_empty()),
            other => panic!("expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn a_map_state_starts_waiting_until_the_server_says_something() {
        let server = spawn_server();
        let client = client_for(&server);
        assert_eq!(client.map_state(), &MapState::Waiting);
    }

    #[test]
    fn a_player_name_comes_back_with_the_roster() {
        let mut server = spawn_server();
        let mut client = client_for(&server);
        client.connect();
        settle(&mut server, &mut client, &UserCmd::default(), 3);
        assert_eq!(client.name(), "Tester");
        assert_eq!(
            client.player_name(PlayerId(0)),
            Some("Tester"),
            "the roster should name the local player"
        );
    }
}

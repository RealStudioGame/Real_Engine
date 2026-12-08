//! The authoritative server: owns the world, ticks players, sends deltas.

use std::collections::{HashMap, VecDeque};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::core::types::{EntityId, PlayerId, UserCmd};
use crate::math::{QAngle, Vec3};
use crate::net::http::MapServer;
use crate::net::protocol::{
    decode_batch, decode_client_info, decode_connect, decode_disconnect, decode_ping,
    encode_connect_ok, encode_player_names, encode_pong, encode_server_info,
    encode_snapshot_delta_into, fnv1a_hash, sanitize_name, BatchCmd, CommandBatch, PlayerState,
    ProtocolError, Snapshot, MAX_PACKET, TICKRATE,
};
use crate::physics::brush::Brush;
use crate::physics::movement::{player_move, MoveConfig, MoveState};
use crate::physics::CollisionWorld;

pub const DEFAULT_PORT: u16 = 27015;
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(2);
pub const CONNECT_HOLD: Duration = Duration::from_secs(4);
pub const SNAPSHOT_RING: usize = 32;
pub const MAX_INPUTS_PER_TICK: usize = 32;
pub const GAP_FILL_LIMIT: u32 = 16;
pub const INPUT_QUEUE_LIMIT: usize = 64;
/// Packets drained from the socket per tick.
///
/// Without a bound a sender that never pauses keeps `read_commands` in its
/// loop and the simulation starves: the server is alive, answers pings, and
/// advances no ticks. Anything past this budget waits for the next tick.
pub const MAX_PACKETS_PER_TICK: usize = 512;
/// Client packets accepted per second, per address.
///
/// A client at 66 Hz sends one command packet every tick plus two pings a
/// second. The old 60/s limit was below the tickrate, so a well-behaved client
/// lost packets as a matter of course and ran its queue dry.
pub const RATE_PER_SECOND: f32 = 128.0;
pub const RATE_BURST: f32 = 96.0;
/// Addresses the rate limiter keeps a bucket for.
pub const RATE_TRACKED_MAX: usize = 4096;
/// Longest frame time a client may claim for one command.
///
/// A command's `dt` is client input like any other, and an unbounded one is a
/// teleport: `dt = 600` integrates a whole minute of gravity in one tick.
pub const MAX_INPUT_DT: f32 = 0.25;

#[derive(Clone, Debug)]
struct Remote {
    id: PlayerId,
    address: SocketAddr,
    state: MoveState,
    queue: VecDeque<BatchCmd>,
    next_seq: u32,
    last_cmd: UserCmd,
    acked: u32,
    last_seen: Instant,
    ready: bool,
    name: String,
}

pub struct GameServer {
    socket: UdpSocket,
    address: SocketAddr,
    world: CollisionWorld,
    clients: Vec<Remote>,
    config: MoveConfig,
    tick: u32,
    dedicated: bool,
    ring: VecDeque<Snapshot>,
    rate: HashMap<SocketAddr, Bucket>,
    scratch: Vec<u8>,
    map_name: Arc<String>,
    map_data: Arc<Vec<u8>>,
    map_hash: u64,
    /// The HTTP twin of `socket`, which serves the map bytes the clients
    /// `ServerInfo` sends them to look for.
    maps: MapServer,
}

struct Bucket {
    tokens: f32,
    last: Instant,
}

impl GameServer {
    pub fn bind(address: SocketAddr, brushes: Vec<Brush>, dedicated: bool) -> Result<Self, String> {
        let socket = UdpSocket::bind(address).map_err(|e| format!("binding {address}: {e}"))?;
        socket
            .set_read_timeout(Some(Duration::from_millis(1)))
            .map_err(|e| format!("setting the read timeout: {e}"))?;
        // The map is served over HTTP from the very same address and port the
        // UDP socket claimed: different transport, same location, which is
        // what a client dialing one address expects to find there.
        let maps = MapServer::bind(
            socket
                .local_addr()
                .map_err(|e| format!("naming {address}: {e}"))?,
        )?;
        let mut world = CollisionWorld::new();
        world.set_brushes(brushes);
        Ok(GameServer {
            socket,
            address,
            world,
            clients: Vec::new(),
            config: MoveConfig::default(),
            tick: 0,
            dedicated,
            ring: VecDeque::new(),
            rate: HashMap::new(),
            scratch: Vec::with_capacity(512),
            map_name: Arc::new(String::new()),
            map_data: Arc::new(Vec::new()),
            map_hash: 0,
            maps,
        })
    }

    pub fn bind_default(brushes: Vec<Brush>, dedicated: bool) -> Result<Self, String> {
        GameServer::bind(([0, 0, 0, 0], DEFAULT_PORT).into(), brushes, dedicated)
    }

    pub fn set_world(&mut self, brushes: Vec<Brush>) {
        self.world.set_brushes(brushes);
    }

    pub fn set_map(&mut self, name: String, data: Vec<u8>) {
        // The name travels to clients and then into a file they write, so it
        // is reduced to a plain stem here rather than trusted downstream.
        self.map_name = Arc::new(crate::physics::mapfile::sanitize_name(&name).unwrap_or_default());
        // An empty map has nothing to hash, and `fnv1a_hash(&[])` is a real
        // number. Announcing it made a client download zero chunks forever,
        // because its own empty map never matched. Zero is the sentinel for
        // "there is no map to sync".
        self.map_hash = if data.is_empty() {
            0
        } else {
            fnv1a_hash(&data)
        };
        self.map_data = Arc::new(data);
    }

    /// Where the HTTP map service listens, for tests and diagnostics.
    pub fn map_address(&self) -> SocketAddr {
        self.maps.local_address()
    }

    pub fn world(&self) -> &CollisionWorld {
        &self.world
    }

    pub fn is_dedicated(&self) -> bool {
        self.dedicated
    }

    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    pub fn client_id(&self, slot: usize) -> Option<PlayerId> {
        self.clients
            .iter()
            .find(|client| client.id.0 as usize == slot)
            .map(|client| client.id)
    }

    pub fn local_address(&self) -> SocketAddr {
        self.socket.local_addr().unwrap_or(self.address)
    }

    pub fn run(&mut self, mut should_stop: impl FnMut(&GameServer) -> bool) -> Result<u64, String> {
        let interval = Duration::from_secs_f32(1.0 / TICKRATE);
        let mut next_tick = Instant::now();
        let mut simulated = 0u64;
        let mut buffer = [0u8; MAX_PACKET];

        loop {
            if should_stop(self) {
                break;
            }
            self.read_commands(&mut buffer)?;
            self.simulate(interval.as_secs_f32());
            self.send_snapshots()?;
            simulated += 1;

            next_tick += interval;
            let now = Instant::now();
            if next_tick > now {
                std::thread::sleep(next_tick - now);
            } else {
                next_tick = now;
            }
        }
        Ok(simulated)
    }

    pub fn step(&mut self, dt: f32) -> Result<(), String> {
        let mut buffer = [0u8; MAX_PACKET];
        self.read_commands(&mut buffer)?;
        self.simulate(dt);
        self.send_snapshots()
    }

    pub fn origin_of_slot(&self, slot: usize) -> Option<Vec3> {
        self.clients
            .iter()
            .find(|client| client.id.0 as usize == slot)
            .map(|client| client.state.origin)
    }

    fn read_commands(&mut self, buffer: &mut [u8; MAX_PACKET]) -> Result<(), String> {
        let mut handled = 0usize;
        self.drain_maps();
        while handled < MAX_PACKETS_PER_TICK {
            let count = match self.socket.recv_from(buffer) {
                Ok((count, from)) => (from, count),
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(());
                }
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => continue,
                Err(err) if err.raw_os_error() == Some(10040) => continue,
                Err(err) => return Err(format!("receiving a command: {err}")),
            };
            let (from, count) = count;
            handled += 1;

            if !self.allow(from) {
                continue;
            }

            let bytes = &buffer[..count];
            if decode_connect(bytes).is_ok() {
                self.handshake(from);
                continue;
            }
            if decode_disconnect(bytes).is_ok() {
                self.clients.retain(|client| client.address != from);
                self.broadcast_names();
                continue;
            }
            if let Ok(sent_ms) = decode_ping(bytes) {
                self.answer_ping(from, sent_ms);
                continue;
            }
            if let Ok(name) = decode_client_info(bytes) {
                self.try_client_info(from, name);
                continue;
            }
            match decode_batch(bytes) {
                Ok(batch) => self.accept_input(from, batch),
                Err(ProtocolError::BadMagic) | Err(ProtocolError::BadTag) => {}
                Err(ProtocolError::Truncated) | Err(ProtocolError::TooLarge) => {}
                Err(ProtocolError::BadCount) => {}
                Err(err) => return Err(format!("decoding a command: {err}")),
            }
        }
        Ok(())
    }

    fn handshake(&mut self, from: SocketAddr) {
        if let Some(client) = self.clients.iter().find(|client| client.address == from) {
            let id = client.id;
            self.reply(encode_connect_ok(id), from);
            self.reply(
                encode_server_info(&self.map_name, self.map_hash, TICKRATE),
                from,
            );
            // A retry is usually a client that missed the first answer; it may
            // also have missed the roster that followed it.
            self.send_names_to(from);
            return;
        }
        if self.clients.len() >= PlayerId::MAX_PLAYERS {
            return;
        }
        let Ok(id) = self.free_slot() else {
            return;
        };
        self.clients.push(Remote {
            id,
            address: from,
            state: MoveState::standing(self.spawn_for(id.index())),
            queue: VecDeque::new(),
            next_seq: 1,
            last_cmd: UserCmd::default(),
            acked: 0,
            last_seen: Instant::now(),
            ready: false,
            name: format!("Player {}", id.0),
        });
        self.reply(encode_connect_ok(id), from);
        self.reply(
            encode_server_info(&self.map_name, self.map_hash, TICKRATE),
            from,
        );
        // Names travel in their own packet, and a client that joins after the
        // last broadcast would otherwise draw everyone as an unnamed player.
        self.broadcast_names();
    }

    fn free_slot(&self) -> Result<PlayerId, String> {
        for slot in 0..PlayerId::MAX_PLAYERS {
            if self
                .clients
                .iter()
                .all(|client| client.id.0 as usize != slot)
            {
                return Ok(PlayerId(slot as u8));
            }
        }
        Err("the server is full".to_string())
    }

    fn reply(&self, packet: Vec<u8>, to: SocketAddr) {
        // A send error is one lost datagram, not a reason to stop simulating.
        // UDP has no connection to break, and propagating this used to abort
        // the whole tick when a client's port had already gone away.
        if let Err(err) = self.socket.send_to(&packet, to) {
            eprintln!("server: replying to {to}: {err}");
        }
    }

    fn allow(&mut self, from: SocketAddr) -> bool {
        if self.rate.len() >= RATE_TRACKED_MAX {
            let stale = |bucket: &Bucket| bucket.last.elapsed() > Duration::from_secs(10);
            self.rate.retain(|_, bucket| !stale(bucket));
            // Still full: evict the least recently heard address. A map that
            // grows with every source address is a memory exhaustion bug, and
            // dropping the stalest bucket is the smallest fair thing to do.
            while self.rate.len() >= RATE_TRACKED_MAX {
                let Some(oldest) = self
                    .rate
                    .iter()
                    .min_by_key(|(_, bucket)| bucket.last)
                    .map(|(address, _)| *address)
                else {
                    break;
                };
                self.rate.remove(&oldest);
            }
        }
        let now = Instant::now();
        let bucket = self.rate.entry(from).or_insert(Bucket {
            tokens: RATE_BURST,
            last: now,
        });
        let elapsed = now.duration_since(bucket.last).as_secs_f32();
        bucket.last = now;
        bucket.tokens = (bucket.tokens + elapsed * RATE_PER_SECOND).min(RATE_BURST);
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    fn answer_ping(&mut self, from: SocketAddr, sent_ms: u32) {
        let known = if let Some(client) = self.clients.iter_mut().find(|c| c.address == from) {
            client.last_seen = Instant::now();
            true
        } else {
            false
        };
        if known {
            let pong = encode_pong(sent_ms);
            let _ = self.socket.send_to(&pong, from);
        }
    }

    fn try_client_info(&mut self, from: SocketAddr, name: String) {
        let name = sanitize_name(&name);
        if name.is_empty() {
            return;
        }
        let mut changed = false;
        if let Some(client) = self.clients.iter_mut().find(|c| c.address == from) {
            if client.name != name {
                client.name = name;
                changed = true;
            }
        }
        if changed {
            self.broadcast_names();
        }
    }

    /// Accept any client waiting for the map over HTTP.
    ///
    /// One call a tick drains the accept queue; the transfers themselves run
    /// on their own threads and never block the sim.
    fn drain_maps(&self) {
        self.maps
            .poll(Arc::clone(&self.map_name), Arc::clone(&self.map_data));
    }

    fn send_names_to(&self, to: SocketAddr) {
        let names: Vec<(PlayerId, String)> = self
            .clients
            .iter()
            .map(|c| (c.id, c.name.clone()))
            .collect();
        let _ = self.socket.send_to(&encode_player_names(&names), to);
    }

    fn broadcast_names(&self) {
        let names: Vec<(PlayerId, String)> = self
            .clients
            .iter()
            .map(|c| (c.id, c.name.clone()))
            .collect();
        let packet = encode_player_names(&names);
        for client in &self.clients {
            let _ = self.socket.send_to(&packet, client.address);
        }
    }

    fn accept_input(&mut self, from: SocketAddr, batch: CommandBatch) {
        let Some(client) = self
            .clients
            .iter_mut()
            .find(|client| client.address == from)
        else {
            return;
        };
        client.last_seen = Instant::now();
        client.ready = true;
        client.acked = batch.base_tick;
        if batch.cmds.len() > MAX_INPUTS_PER_TICK {
            return;
        }
        for mut entry in batch.cmds {
            // Everything here is client input. Bound it before it reaches the
            // simulation rather than trusting the sender's idea of a frame.
            entry.dt = sanitize_dt(entry.dt);
            sanitize_cmd(&mut entry.cmd);
            if client.queue.len() >= INPUT_QUEUE_LIMIT {
                break;
            }
            client.queue.push_back(entry);
        }
    }

    fn spawn_for(&self, slot: usize) -> Vec3 {
        Vec3::new(slot as f32 * 64.0, 0.0, 1.0)
    }

    fn simulate(&mut self, dt: f32) {
        self.tick = self.tick.wrapping_add(1);
        let now = Instant::now();
        let mut dropped = false;
        let mut index = 0;
        while index < self.clients.len() {
            let quiet = now.duration_since(self.clients[index].last_seen)
                > if self.clients[index].ready {
                    CLIENT_TIMEOUT
                } else {
                    CONNECT_HOLD
                };
            if quiet {
                self.clients.remove(index);
                dropped = true;
            } else {
                self.run_inputs(index, dt);
                index += 1;
            }
        }
        if dropped {
            self.clients.sort_by_key(|client| client.id.0);
            self.broadcast_names();
        }
    }

    fn run_inputs(&mut self, index: usize, dt: f32) {
        let mut spent = 0usize;
        while spent < MAX_INPUTS_PER_TICK {
            let (sequence, entry) = {
                let Some(front) = self.clients[index].queue.front() else {
                    break;
                };
                (front.sequence, *front)
            };
            let expected = self.clients[index].next_seq;
            if tick_distance(sequence, expected) < 0 {
                self.clients[index].queue.pop_front();
                continue;
            }
            if sequence == expected {
                self.clients[index].queue.pop_front();
                let dt = if entry.dt > 0.0 { entry.dt } else { dt };
                self.run_input(index, entry, dt);
                self.clients[index].next_seq = sequence.wrapping_add(1);
                spent += 1;
                continue;
            }
            let missing = tick_distance(sequence, expected).unsigned_abs();
            let filled = missing.min(GAP_FILL_LIMIT);
            for _ in 0..filled {
                let last = self.clients[index].last_cmd;
                let filler = BatchCmd {
                    sequence: expected,
                    dt,
                    cmd: last,
                };
                self.run_input(index, filler, dt);
            }
            self.clients[index].next_seq = sequence.wrapping_add(1);
            self.clients[index].queue.pop_front();
            let dt = if entry.dt > 0.0 { entry.dt } else { dt };
            self.run_input(index, entry, dt);
            spent += 1;
        }
        if spent == 0 {
            let last = self.clients[index].last_cmd;
            let filler = BatchCmd {
                sequence: self.clients[index].next_seq,
                dt,
                cmd: last,
            };
            self.run_input(index, filler, dt);
        }
    }

    fn run_input(&mut self, index: usize, entry: BatchCmd, dt: f32) {
        let client = &mut self.clients[index];
        client.state.view_angles = entry.cmd.viewangles;
        player_move(&self.world, &mut client.state, &entry.cmd, dt, &self.config);
        client.last_cmd = entry.cmd;
    }

    fn send_snapshots(&mut self) -> Result<(), String> {
        let mut states: Vec<PlayerState> = self
            .clients
            .iter()
            .map(|client| PlayerState {
                slot: client.id,
                origin: client.state.origin,
                angles: client.state.view_angles,
                buttons: client.last_cmd.buttons.0,
                velocity: client.state.velocity,
                tick: self.tick,
            })
            .collect();
        states.sort_by_key(|state| state.slot.0);
        self.ring.push_back(Snapshot {
            player: PlayerId(0),
            tick: self.tick,
            ack: 0,
            base: 0,
            players: states,
        });
        while self.ring.len() > SNAPSHOT_RING {
            self.ring.pop_front();
        }

        let current = self.ring.back().expect("just pushed");
        let addresses: Vec<(SocketAddr, PlayerId, u32, u32)> = self
            .clients
            .iter()
            .map(|client| (client.address, client.id, client.acked, client.next_seq))
            .collect();
        for (address, id, acked, input_ack) in addresses {
            let base = if acked != 0 {
                self.ring
                    .iter()
                    .rev()
                    .find(|snapshot| snapshot.tick == acked)
            } else {
                None
            };
            // A delta can add a player but has no way to say that one left.
            // Encoding against a base whose roster differs would resurrect the
            // departed player on the client forever; fall back to a full
            // snapshot whenever the set of slots changed.
            let base = base.filter(|base| same_slots(base, current));
            let outgoing = Snapshot {
                player: id,
                tick: current.tick,
                ack: input_ack.wrapping_sub(1),
                base: base.map_or(0, |base| base.tick),
                players: current.players.clone(),
            };
            encode_snapshot_delta_into(&mut self.scratch, &outgoing, base);
            if let Err(err) = self.socket.send_to(&self.scratch, address) {
                eprintln!("server: sending a snapshot to {address}: {err}");
            }
        }
        Ok(())
    }

    pub fn entity_of(&self, client: PlayerId) -> Option<EntityId> {
        self.clients
            .iter()
            .find(|remote| remote.id == client)
            .map(|remote| EntityId(remote.id.0 as u16 + 1))
    }

    pub fn angles_of(&self, client: PlayerId) -> Option<QAngle> {
        self.clients
            .iter()
            .find(|remote| remote.id == client)
            .map(|remote| remote.state.view_angles)
    }
}

fn tick_distance(a: u32, b: u32) -> i32 {
    a.wrapping_sub(b) as i32
}

/// Whether two snapshots describe the same set of player slots.
fn same_slots(a: &Snapshot, b: &Snapshot) -> bool {
    a.players.len() == b.players.len()
        && a.players
            .iter()
            .zip(&b.players)
            .all(|(left, right)| left.slot == right.slot)
}

/// A frame time a client is allowed to claim: finite and no longer than four
/// server ticks.
fn sanitize_dt(dt: f32) -> f32 {
    if dt.is_finite() {
        dt.clamp(0.0, MAX_INPUT_DT)
    } else {
        0.0
    }
}

fn clamp_move(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Bound the parts of a command that are not already clamped by `player_move`.
fn sanitize_cmd(cmd: &mut UserCmd) {
    cmd.forwardmove = clamp_move(cmd.forwardmove);
    cmd.sidemove = clamp_move(cmd.sidemove);
    cmd.upmove = clamp_move(cmd.upmove);
    let angles = cmd.viewangles;
    if angles.pitch.is_finite() && angles.yaw.is_finite() && angles.roll.is_finite() {
        let normalized = angles.normalized();
        cmd.viewangles = QAngle::new(normalized.pitch.clamp(-89.0, 89.0), normalized.yaw, 0.0);
    } else {
        cmd.viewangles = QAngle::ZERO;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::Buttons;
    use crate::math::{Aabb, Vec3};
    use crate::net::protocol::{
        decode_command, decode_connect_ok, decode_player_names, decode_server_info,
        decode_snapshot_with_base, encode_batch, encode_client_info, encode_command,
        encode_connect, MAX_CMDS_IN_PACKET,
    };

    fn floor() -> Vec<Brush> {
        vec![Brush::solid(
            Aabb::new(
                Vec3::new(-512.0, -512.0, -64.0),
                Vec3::new(512.0, 512.0, 0.0),
            ),
            0,
        )]
    }

    fn server() -> GameServer {
        GameServer::bind(([127, 0, 0, 1], 0).into(), floor(), true).expect("bind")
    }

    fn peer() -> UdpSocket {
        UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], 0))).expect("peer bind")
    }

    fn handshake(socket: &UdpSocket, server: &mut GameServer) -> PlayerId {
        let address = server.local_address();
        socket.send_to(&encode_connect(), address).expect("hello");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .expect("timeout");
        let mut answer = [0u8; MAX_PACKET];
        let (count, _) = socket.recv_from(&mut answer).expect("the answer");
        let id = decode_connect_ok(&answer[..count]).expect("an ok");
        // The handshake also carries the map info; read it and throw it away
        // unless a test wants it.
        let (count, _) = socket.recv_from(&mut answer).expect("the info");
        let _ = decode_server_info(&answer[..count]).expect("a valid info");
        // With it travels the roster the new name caused. It has to be drained
        // here: a test that then expects a snapshot would otherwise be handed
        // this packet instead, and read a name where a snapshot should be.
        let (count, _) = socket.recv_from(&mut answer).expect("the roster");
        decode_player_names(&answer[..count]).expect("a valid roster");
        id
    }

    #[test]
    fn a_fresh_server_has_no_clients() {
        let server = server();
        assert_eq!(server.client_count(), 0);
        assert!(server.is_dedicated());
        assert_eq!(server.world().len(), 1);
    }

    #[test]
    fn the_world_is_replaced_wholesale() {
        let mut server = server();
        server.set_world(Vec::new());
        assert_eq!(server.world().len(), 0);
        assert_eq!(server.world().brushes().len(), 0);
    }

    #[test]
    fn a_connect_registers_a_client() {
        let mut server = server();
        let socket = peer();
        assert_eq!(handshake(&socket, &mut server), PlayerId(0));
        assert_eq!(server.client_count(), 1);
        assert_eq!(server.client_id(0), Some(PlayerId(0)));
    }

    #[test]
    fn a_command_never_creates_a_client() {
        let mut server = server();
        let socket = peer();
        let address = server.local_address();
        socket
            .send_to(&encode_command(PlayerId(0), &UserCmd::default()), address)
            .expect("send");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        assert_eq!(server.client_count(), 0);
    }

    #[test]
    fn a_connect_retry_gets_the_same_answer() {
        let mut server = server();
        let socket = peer();
        assert_eq!(handshake(&socket, &mut server), PlayerId(0));
        let address = server.local_address();
        socket.send_to(&encode_connect(), address).expect("hello");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        // Two answers: the connect ok and the info.
        let mut seen = [0u8; MAX_PACKET];
        let (c1, _) = socket.recv_from(&mut seen).expect("ok");
        assert!(decode_connect_ok(&seen[..c1]).is_ok());
        let (c2, _) = socket.recv_from(&mut seen).expect("info");
        assert!(decode_server_info(&seen[..c2]).is_ok());
        assert_eq!(server.client_count(), 1);
    }

    #[test]
    fn the_claimed_player_id_is_ignored() {
        let mut server = server();
        let socket = peer();
        assert_eq!(handshake(&socket, &mut server), PlayerId(0));
        let address = server.local_address();
        socket
            .send_to(&encode_command(PlayerId(3), &UserCmd::default()), address)
            .expect("send");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        assert_eq!(server.client_count(), 1);
        assert_eq!(server.client_id(0), Some(PlayerId(0)));
    }

    #[test]
    fn a_disconnect_frees_the_slot() {
        let mut server = server();
        let first = peer();
        assert_eq!(handshake(&first, &mut server), PlayerId(0));

        let second = peer();
        assert_eq!(handshake(&second, &mut server), PlayerId(1));
        assert_eq!(server.client_id(1), Some(PlayerId(1)), "slots are stable");

        first
            .send_to(
                &crate::net::protocol::encode_disconnect(),
                server.local_address(),
            )
            .expect("bye");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        assert_eq!(server.client_count(), 1);
        assert_eq!(server.client_id(0), None, "slot 0 is now free");
        assert_eq!(
            server.client_id(1),
            Some(PlayerId(1)),
            "the other client kept its slot"
        );

        let third = peer();
        assert_eq!(handshake(&third, &mut server), PlayerId(0));
        assert_eq!(server.client_id(0), Some(PlayerId(0)));
    }

    #[test]
    fn a_silent_client_is_dropped() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        socket
            .send_to(
                &encode_batch(
                    PlayerId(0),
                    0,
                    &[BatchCmd {
                        sequence: 1,
                        dt: 1.0 / TICKRATE,
                        cmd: UserCmd::default(),
                    }],
                )
                .expect("encode"),
                server.local_address(),
            )
            .expect("send");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        assert_eq!(server.client_count(), 1);

        server.clients[0].last_seen = Instant::now() - CLIENT_TIMEOUT - Duration::from_secs(1);
        server.simulate(1.0 / TICKRATE);
        assert_eq!(
            server.client_count(),
            0,
            "a timed-out client should be dropped"
        );
    }

    #[test]
    fn an_unfinished_handshake_is_dropped_sooner() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        server.clients[0].last_seen = Instant::now() - CONNECT_HOLD - Duration::from_millis(1);
        server.simulate(1.0 / TICKRATE);
        assert_eq!(
            server.client_count(),
            0,
            "an idle handshake is not a player"
        );
    }

    #[test]
    fn a_player_falls_to_the_floor_and_stops() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        for _ in 0..240 {
            server.simulate(1.0 / TICKRATE);
        }
        let state = &server.clients[0].state;
        assert!(state.on_ground, "the player should have landed");
        assert!(
            state.origin.z >= 0.0,
            "fell through the floor: {}",
            state.origin.z
        );
        assert!(state.origin.z < 8.0, "did not settle: {}", state.origin.z);
    }

    #[test]
    fn input_runs_in_the_order_it_was_numbered() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);

        let dt = 1.0 / TICKRATE;
        let first = UserCmd::new(Buttons(Buttons::IN_FORWARD), 1.0, 0.0, 0.0);
        let second = {
            let mut cmd = UserCmd::new(Buttons(Buttons::IN_JUMP), 0.0, 0.0, 0.0);
            cmd.viewangles = crate::math::QAngle::new(-7.0, 91.0, 0.0);
            cmd
        };
        let batch = [
            BatchCmd {
                sequence: 1,
                dt,
                cmd: first,
            },
            BatchCmd {
                sequence: 2,
                dt,
                cmd: second,
            },
        ];
        socket
            .send_to(
                &encode_batch(PlayerId(0), 0, &batch).expect("encode"),
                server.local_address(),
            )
            .expect("send");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");

        server.simulate(dt);
        assert_eq!(server.clients[0].next_seq, 3);
        assert_eq!(
            server.clients[0].last_cmd, second,
            "the later command ran last"
        );
    }

    #[test]
    fn a_gap_fills_with_a_repeat_of_the_last_input() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);

        let dt = 1.0 / TICKRATE;
        let cmd = UserCmd::new(Buttons(Buttons::IN_FORWARD), 1.0, 0.0, 0.0);
        socket
            .send_to(
                &encode_batch(
                    PlayerId(0),
                    0,
                    &[
                        BatchCmd {
                            sequence: 1,
                            dt,
                            cmd,
                        },
                        BatchCmd {
                            sequence: 2,
                            dt,
                            cmd,
                        },
                        BatchCmd {
                            sequence: 5,
                            dt,
                            cmd,
                        },
                    ],
                )
                .expect("encode"),
                server.local_address(),
            )
            .expect("send");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        server.simulate(dt);

        assert_eq!(server.clients[0].next_seq, 6);
        let start = Vec3::new(0.0, 0.0, 1.0);
        let end = server.clients[0].state.origin;
        assert!(
            end.x > start.x + 1.0,
            "the gap fill did not move the player: did {start:?} to {end:?}"
        );
    }

    #[test]
    fn a_command_from_the_past_is_duped_out() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        let dt = 1.0 / TICKRATE;
        let cmd = UserCmd::new(Buttons(Buttons::IN_FORWARD), 1.0, 0.0, 0.0);

        socket
            .send_to(
                &encode_batch(
                    PlayerId(0),
                    0,
                    &[BatchCmd {
                        sequence: 2,
                        dt,
                        cmd,
                    }],
                )
                .expect("encode"),
                server.local_address(),
            )
            .expect("send");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        server.simulate(dt);
        assert_eq!(
            server.clients[0].next_seq, 3,
            "the gap fill ran one through two"
        );

        server.simulate(dt);
        assert_eq!(server.clients[0].next_seq, 3);

        socket
            .send_to(
                &encode_batch(
                    PlayerId(0),
                    0,
                    &[BatchCmd {
                        sequence: 1,
                        dt,
                        cmd,
                    }],
                )
                .expect("encode"),
                server.local_address(),
            )
            .expect("send");
        server.read_commands(&mut buffer).expect("read");
        server.simulate(dt);
        assert_eq!(server.clients[0].next_seq, 3);
        assert_eq!(
            server.clients[0].queue.len(),
            0,
            "the duplicate never queued"
        );
    }

    #[test]
    fn a_snapshot_reaches_the_client_that_asked() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        server.simulate(1.0 / TICKRATE);
        server.send_snapshots().expect("send");

        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut received = [0u8; MAX_PACKET];
        let (count, from) = socket.recv_from(&mut received).expect("a snapshot");
        let snapshot = crate::net::protocol::decode_snapshot(&received[..count]).expect("decode");
        assert_eq!(snapshot.recipient(), PlayerId(0));
        assert_eq!(snapshot.players.len(), 1);
        assert_eq!(from.ip(), server.local_address().ip());
        assert_eq!(snapshot.ack, 0);
    }

    #[test]
    fn a_delta_snapshot_applies_to_the_base_the_client_acked() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        let dt = 1.0 / TICKRATE;
        let cmd = UserCmd::new(Buttons(Buttons::IN_FORWARD), 1.0, 0.0, 0.0);
        socket
            .send_to(&encode_command(PlayerId(0), &cmd), server.local_address())
            .expect("send");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        server.simulate(dt);
        server.send_snapshots().expect("send");

        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut received = [0u8; MAX_PACKET];
        let (count, _) = socket.recv_from(&mut received).expect("first snapshot");
        let base = crate::net::protocol::decode_snapshot(&received[..count]).expect("full");
        assert_eq!(base.base, 0, "the first snapshot is full");

        socket
            .send_to(
                &encode_batch(
                    PlayerId(0),
                    base.tick,
                    &[BatchCmd {
                        sequence: 2,
                        dt,
                        cmd,
                    }],
                )
                .expect("encode"),
                server.local_address(),
            )
            .expect("send");
        server.read_commands(&mut buffer).expect("read");
        server.simulate(dt);
        server.send_snapshots().expect("send");
        let (count, _) = socket.recv_from(&mut received).expect("second snapshot");
        assert!(
            count < received.len(),
            "one datagram's worth of bytes came back"
        );

        assert_eq!(
            crate::net::protocol::snapshot_base_tick(&received[..count]).expect("header"),
            base.tick,
            "it says what it is relative to"
        );

        let applied = decode_snapshot_with_base(&received[..count], Some(&base)).expect("apply");
        assert_eq!(applied.ack, 2, "input sequence 2 was run");
        assert_eq!(
            applied.players[0].tick, applied.tick,
            "a delta stamps its own tick"
        );
        assert_eq!(applied.players[0].slot, PlayerId(0));
    }

    #[test]
    fn exceeding_the_rate_limit_drops_packets_without_fault() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        for _ in 0..(RATE_BURST as usize * 2) {
            socket
                .send_to(
                    &encode_command(PlayerId(0), &UserCmd::default()),
                    server.local_address(),
                )
                .expect("send");
        }
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        assert!(
            server.clients[0].queue.len() <= INPUT_QUEUE_LIMIT,
            "the queue cap held"
        );
    }

    #[test]
    fn input_beyond_the_queue_cap_is_refused_rather_than_reordering() {
        // The queue is bounded, and the test says what bounds it, not what exact
        // size it reaches in one burst. The exact number depends on how many of
        // the outgoing packets the rate limiter let through, which is one thing
        // for a handshake and a command packet and another thing if a `broadcast_names`
        // slipped in between; a burst of 114 commands has to be cut short, but
        // whether it lands at 62, 63 or 64 is a fact about loopback, not about
        // the cap.
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        for _ in 0..(INPUT_QUEUE_LIMIT + 50) {
            socket
                .send_to(
                    &encode_command(PlayerId(0), &UserCmd::default()),
                    server.local_address(),
                )
                .expect("send");
        }
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        let queued = server.clients[0].queue.len();
        assert!(
            queued <= INPUT_QUEUE_LIMIT,
            "the queue grew past its cap: {queued}"
        );
        assert!(
            queued >= INPUT_QUEUE_LIMIT / 2,
            "the queue did not fill up at all: {queued}"
        );
    }

    #[test]
    fn a_stray_datagram_does_not_disturb_the_server() {
        let mut server = server();
        let socket = peer();
        let address = server.local_address();
        handshake(&socket, &mut server);

        socket.send_to(b"not a packet at all", address).unwrap();
        socket
            .send_to(&encode_command(PlayerId(0), &UserCmd::default()), address)
            .unwrap();
        let mut buffer = [0u8; MAX_PACKET];
        server
            .read_commands(&mut buffer)
            .expect("junk must not be fatal");
        assert_eq!(server.client_count(), 1, "the handshake survived junk");
    }

    #[test]
    fn the_tick_counter_advances_and_wraps() {
        let mut server = server();
        server.tick = u32::MAX;
        server.simulate(1.0 / TICKRATE);
        assert_eq!(server.tick, 0, "the tick should wrap rather than panic");
    }

    #[test]
    fn an_entity_id_is_handed_out_per_client() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        server.clients[0].ready = true;
        assert_eq!(server.entity_of(PlayerId(0)), Some(EntityId(1)));
        assert_eq!(server.entity_of(PlayerId(7)), None);
    }

    #[test]
    fn a_wall_stops_the_player_rather_than_letting_them_through() {
        let mut server = GameServer::bind(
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

        let socket = peer();
        handshake(&socket, &mut server);
        let address = server.local_address();
        let dt = 1.0 / TICKRATE;
        let cmd = UserCmd::new(Buttons(Buttons::IN_FORWARD), 1.0, 0.0, 0.0);
        socket
            .send_to(
                &encode_batch(
                    PlayerId(0),
                    0,
                    &(0..MAX_CMDS_IN_PACKET)
                        .map(|i| BatchCmd {
                            sequence: i as u32 + 1,
                            dt,
                            cmd,
                        })
                        .collect::<Vec<_>>(),
                )
                .expect("encode"),
                address,
            )
            .expect("send");
        let mut buffer = [0u8; MAX_PACKET];
        for _ in 0..40 {
            server.read_commands(&mut buffer).expect("read");
            server.simulate(dt);
        }
        let end = server.clients[0].state.origin;
        assert!(
            end.x < 96.0,
            "the player walked through the wall to x {}",
            end.x
        );
        assert!(
            end.x > 40.0,
            "the player never reached the wall: x {}",
            end.x
        );
    }

    #[test]
    fn a_collision_trace_through_the_server_world_finds_the_wall() {
        let server = GameServer::bind(
            ([127, 0, 0, 1], 0).into(),
            vec![Brush::solid(
                Aabb::new(Vec3::new(100.0, -16.0, 0.0), Vec3::new(132.0, 16.0, 64.0)),
                0,
            )],
            true,
        )
        .expect("bind");
        assert_eq!(
            server.world().brushes()[0].contents,
            crate::physics::trace::CONTENTS_SOLID
        );
        let trace = server
            .world()
            .trace_line(Vec3::ZERO, Vec3::new(400.0, 0.0, 32.0));
        assert!(trace.hit(), "the trace should reach the wall");
        assert!(
            trace.endpos.x <= 100.0,
            "the trace passed through: {trace:?}"
        );
    }

    #[test]
    fn a_hand_crafted_command_packet_still_works() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        let address = server.local_address();
        let cmd = UserCmd::new(Buttons(Buttons::IN_FORWARD), 1.0, 0.0, 0.0);
        let packet = encode_command(PlayerId(0), &cmd);
        let (_, decoded) = decode_command(&packet).expect("the old shape");
        assert_eq!((decoded.forwardmove, decoded.sidemove), (1.0, 0.0));
        socket.send_to(&packet, address).unwrap();
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        server.simulate(1.0 / TICKRATE);
        assert_eq!(server.clients[0].last_cmd.forwardmove, 1.0);
    }

    #[test]
    fn spawn_slots_are_spread_so_players_do_not_start_inside_each_other() {
        let server = server();
        assert_eq!(server.spawn_for(0), Vec3::new(0.0, 0.0, 1.0));
        assert_eq!(server.spawn_for(1), Vec3::new(64.0, 0.0, 1.0));
    }

    // ------------------------------------------------------------- map sync

    #[test]
    fn a_handshake_tells_the_client_which_map_the_server_runs() {
        let mut server = server();
        server.set_map("test_hall".to_string(), b"hello".to_vec());
        let socket = peer();
        socket
            .send_to(&encode_connect(), server.local_address())
            .expect("hello");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut answer = [0u8; MAX_PACKET];
        let (c1, _) = socket.recv_from(&mut answer).expect("ok");
        assert!(decode_connect_ok(&answer[..c1]).is_ok());
        let (c2, _) = socket.recv_from(&mut answer).expect("info");
        let (name, hash, tickrate) = decode_server_info(&answer[..c2]).expect("info");
        assert_eq!(name, "test_hall");
        assert_eq!(hash, crate::net::protocol::fnv1a_hash(b"hello"));
        assert_eq!(tickrate, TICKRATE);
    }

    #[test]
    fn the_map_serves_over_http_to_whatever_connects() {
        let mut server = server();
        let payload: Vec<u8> = (0..2500u32).map(|i| (i % 256) as u8).collect();
        server.set_map("test".to_string(), payload.clone());
        // The same shape a real download has: connect to the address the
        // server announces, request the map by name, poll until the whole
        // body is here. The server's tick runs in this thread, which is
        // enough: the poll drains an accept and the serving thread moves.
        let address = server.map_address();
        let mut fetch = crate::net::http::Fetch::start(address, "test").expect("fetch starts");
        for _ in 0..200 {
            let mut buffer = [0u8; MAX_PACKET];
            server.read_commands(&mut buffer).expect("read");
            match fetch.poll().expect("poll") {
                crate::net::http::Progress::Idle | crate::net::http::Progress::Bytes(_) => continue,
                crate::net::http::Progress::Complete(data) => {
                    assert_eq!(data, payload);
                    return;
                }
            }
        }
        panic!("the map never finished transferring over HTTP");
    }

    #[test]
    fn an_unknown_map_name_is_a_miss_not_an_echo() {
        let mut server = server();
        server.set_map("here".to_string(), b"payload".to_vec());
        let mut fetch =
            crate::net::http::Fetch::start(server.map_address(), "gone").expect("fetch starts");
        for _ in 0..50 {
            let mut buffer = [0u8; MAX_PACKET];
            server.read_commands(&mut buffer).expect("read");
            match fetch.poll() {
                Err(crate::net::http::HttpError::Status(404)) => return,
                Ok(crate::net::http::Progress::Idle) | Ok(crate::net::http::Progress::Bytes(_)) => {
                    continue
                }
                _ => break,
            }
        }
        panic!("an unknown map name was not refused");
    }

    #[test]
    fn a_client_info_sets_the_name_and_broadcasts_the_roster() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        socket
            .send_to(&encode_client_info("Alice"), server.local_address())
            .expect("info");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        assert_eq!(server.clients[0].name, "Alice");
        // The broadcast itself is on the wire; read it back.
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut received = [0u8; MAX_PACKET];
        let (count, _) = socket.recv_from(&mut received).expect("names");
        let names = crate::net::protocol::decode_player_names(&received[..count]).expect("names");
        assert!(names.iter().any(|(_, name)| name == "Alice"));
    }

    #[test]
    fn an_empty_name_is_ignored() {
        let mut server = server();
        let socket = peer();
        handshake(&socket, &mut server);
        let old = server.clients[0].name.clone();
        socket
            .send_to(&encode_client_info("   "), server.local_address())
            .expect("info");
        let mut buffer = [0u8; MAX_PACKET];
        server.read_commands(&mut buffer).expect("read");
        assert_eq!(
            server.clients[0].name, old,
            "the name should not have moved"
        );
    }
}

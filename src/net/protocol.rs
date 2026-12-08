//! The wire protocol between `server.dll` and `client.dll`.
//!
//! Both modules are separate DLLs in separate processes, so the only thing they
//! share is this file. The layout is hand-rolled little-endian byte arrays
//! rather than a serialisation format: a packet has to be built and consumed at
//! tick rate, and a hand-rolled layout has no reflection, no accidental
//! parameters, and no surprises.
//!
//! Every packet starts with a magic number and a tag. Anything that does not
//! start with the magic is rejected before its length is trusted, which is what
//! keeps a stray datagram from being read as a valid snapshot.
//!
//! # The connection model
//!
//! The old protocol let any UDP datagram from any address create a player, which
//! meant a port scan was sixteen phantom clients. Version 2 has a real
//! handshake: a client announces itself with a [`PacketTag::Connect`], and the
//! server replies [`PacketTag::ConnectOk`] with the player slot it assigned.
//! A command from an address that never connected is thrown away.
//!
//! # Delta snapshots
//!
//! A snapshot is sent relative to the last snapshot a client acknowledged, as
//! reported by the `base_tick` field of its command packets. Fields the base
//! already carries are skipped; players that did not change at all cost two
//! bytes.
//!
//! # Acknowledged input
//!
//! Command packets carry the sequence numbers of the buffered commands and each
//! command's own `dt`, so the server runs the input the client sent in the order
//! it sent it, at the rate the client actually produced it. The snapshot header
//! carries the newest input sequence the server has run, which is what lets the
//! client drop the history it keeps for reconciliation.
//!
//! # Version 4: map sync and player names
//!
//! Version 4 added the packets a client needs before it can join a server
//! whose map it does not have. [`PacketTag::ServerInfo`] tells the client
//! which map the server is running and its FNV-1a hash;
//! [`PacketTag::ClientInfo`] carries the player's chosen name, and
//! [`PacketTag::PlayerNames`] broadcasts the roster so other clients can draw
//! a name above each head. The map itself moved off this protocol at the same
//! time it gained its hash: it once travelled as [`PacketTag`] chunks over
//! these datagrams, which was a slow retry engine all of its own, and now
//! downloads over the small HTTP channel in [`crate::net::http`] instead.
//!
//! # Version 5: maps over HTTP, and only maps
//!
//! Ends of this protocol carry state now and nothing else. `ServerInfo` still
//! names the map and its hash - that is a one-packet announcement, exactly the
//! shape a datagram is good at - but the bytes download over HTTP, so the
//! request/re-chunk/re-request machinery and its packets are gone.

use crate::core::types::{PlayerId, UserCmd};
use crate::math::{QAngle, Vec3};

/// Identifies our protocol on the wire.
///
/// A different engine, or a random packet, will not match this.
pub const MAGIC: u32 = 0x5245_4E31; // "REN1"

/// Tickrate the server simulates at, matching the single-player loop.
pub const TICKRATE: f32 = 66.0;

/// Largest UDP payload we are willing to read.
///
/// 1500 is the usual Ethernet MTU; anything larger would be fragmented, which
/// costs more than the extra state would save.
pub const MAX_PACKET: usize = 1500;

/// Protocol version, bumped when the layout changes incompatibly.
///
/// * 1: original command/snapshot pair.
/// * 2: the handshake, and acknowledged delta snapshots.
/// * 3: `cmd.sequence` and per-player `state.tick` travel on the wire.
/// * 4: map sync and player names.
/// * 5: map bytes moved to the HTTP channel; the chunk packets are gone.
pub const VERSION: u8 = 5;

/// Longest display name accepted on the wire, in bytes.
///
/// A name is text on a nametag, not a buffer. The limit is in bytes rather
/// than characters because that is the unit the packet writer and the server
/// both measure; capping in characters lets a 32-character Cyrillic name be
/// 64 bytes and get silently dropped by the server.
pub const MAX_NAME_BYTES: usize = 32;

/// Longest map name accepted on the wire, in bytes.
pub const MAX_MAP_NAME_BYTES: usize = 64;

/// Truncate `text` to at most `max` bytes without splitting a UTF-8 character.
pub fn truncate_bytes(text: &str, max: usize) -> &str {
    let mut length = text.len().min(max);
    while length > 0 && !text.is_char_boundary(length) {
        length -= 1;
    }
    &text[..length]
}

/// A display name as it is allowed to travel: trimmed, printable, capped.
///
/// Control characters are stripped rather than escaped: a name goes into a
/// console line and a nametag, and a carriage return or a terminal escape
/// sequence there is a way to forge output, not a way to spell a name.
pub fn sanitize_name(name: &str) -> String {
    let cleaned: String = name.trim().chars().filter(|ch| !ch.is_control()).collect();
    truncate_bytes(&cleaned, MAX_NAME_BYTES).to_string()
}

/// A stable hash for map verification.
///
/// FNV-1a, 64-bit: cheap enough to compute on every map load, and different
/// enough that two distinct maps agree only by astronomical accident. It is
/// deliberately *not* a cryptographic hash — the threat model is "the file is
/// corrupt or the wrong file", not "somebody is trying to forge a map".
pub fn fnv1a_hash(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for &byte in data {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// What a packet is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketTag {
    /// Client to server: please assign me a player slot.
    Connect,
    /// Server to client: the slot is yours.
    ConnectOk,
    /// Client to server: drop me.
    Disconnect,
    /// Client to server: this player's buffered input for one or more ticks.
    Command,
    /// Server to client: the world state after a tick, possibly a delta.
    Snapshot,
    /// Client to server: measure my round-trip time.
    Ping,
    /// Server to client: the round-trip sample, echoed back untouched.
    Pong,
    /// Server to client: which map this is, and its hash.
    ServerInfo,
    /// Client to server: my display name.
    ClientInfo,
    /// Server to client: everybody's display names.
    PlayerNames,
}

impl PacketTag {
    fn to_u8(self) -> u8 {
        match self {
            PacketTag::Connect => 1,
            PacketTag::ConnectOk => 2,
            PacketTag::Disconnect => 3,
            PacketTag::Command => 4,
            PacketTag::Snapshot => 5,
            PacketTag::Ping => 6,
            PacketTag::Pong => 7,
            PacketTag::ServerInfo => 8,
            PacketTag::ClientInfo => 9,
            PacketTag::PlayerNames => 10,
        }
    }

    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(PacketTag::Connect),
            2 => Some(PacketTag::ConnectOk),
            3 => Some(PacketTag::Disconnect),
            4 => Some(PacketTag::Command),
            5 => Some(PacketTag::Snapshot),
            6 => Some(PacketTag::Ping),
            7 => Some(PacketTag::Pong),
            8 => Some(PacketTag::ServerInfo),
            9 => Some(PacketTag::ClientInfo),
            10 => Some(PacketTag::PlayerNames),
            _ => None,
        }
    }
}

/// One player's state as the server sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerState {
    /// Which player this is.
    pub slot: PlayerId,
    pub origin: Vec3,
    pub angles: QAngle,
    pub buttons: u32,
    pub velocity: Vec3,
    /// Tick this state was produced on.
    pub tick: u32,
}

/// Everything the server tells a client each tick.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// Which client this is for.
    pub player: PlayerId,
    pub tick: u32,
    /// The newest input sequence the server has run for this client.
    pub ack: u32,
    /// The tick this snapshot is a delta against, or 0 for a full snapshot.
    pub base: u32,
    /// The players the server runs, in slot order.
    pub players: Vec<PlayerState>,
}

impl Snapshot {
    /// The player a snapshot is addressed to.
    pub fn recipient(&self) -> PlayerId {
        self.player
    }

    /// State of a given player, if the server sent one.
    pub fn state_of(&self, slot: usize) -> Option<PlayerState> {
        self.players
            .iter()
            .find(|state| state.slot.0 as usize == slot)
            .copied()
    }
}

/// Why a packet could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    /// Not one of ours, or not a packet at all.
    BadMagic,
    /// Ours, but a version this build does not speak.
    BadVersion,
    /// A tag this build does not know.
    BadTag,
    /// The packet ended in the middle of a field.
    Truncated,
    /// The packet was longer than we are willing to allocate for.
    TooLarge,
    /// A snapshot sent as a delta needs the snapshot it is a delta against.
    NeedsBase,
    /// The snapshot is relative to a base the receiver no longer has.
    LostBase,
    /// A count or index lied about what follows it.
    BadCount,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            ProtocolError::BadMagic => "not a Real Engine packet",
            ProtocolError::BadVersion => "packet is from another protocol version",
            ProtocolError::BadTag => "unknown packet type",
            ProtocolError::Truncated => "packet ended early",
            ProtocolError::TooLarge => "packet is too large",
            ProtocolError::NeedsBase => "delta snapshot without a base to apply",
            ProtocolError::LostBase => "delta snapshot's base is gone; a full one is needed",
            ProtocolError::BadCount => "a counter ran past the end of the packet",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ProtocolError {}

/// Growable byte writer used by every packet type.
struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    fn with_capacity(hint: usize) -> Self {
        Writer {
            bytes: Vec::with_capacity(hint),
        }
    }

    fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn f32(&mut self, value: f32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn vec3(&mut self, value: Vec3) {
        self.f32(value.x);
        self.f32(value.y);
        self.f32(value.z);
    }

    fn angle(&mut self, value: QAngle) {
        self.f32(value.pitch);
        self.f32(value.yaw);
        self.f32(value.roll);
    }

    fn string(&mut self, text: &str) {
        let bytes = truncate_bytes(text, u16::MAX as usize).as_bytes();
        self.u16(bytes.len() as u16);
        self.bytes.extend_from_slice(bytes);
    }
}

/// Reader over a received packet.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Reader { bytes, at: 0 }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], ProtocolError> {
        let end = self.at.checked_add(count).ok_or(ProtocolError::Truncated)?;
        if end > self.bytes.len() {
            return Err(ProtocolError::Truncated);
        }
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, ProtocolError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ProtocolError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, ProtocolError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, ProtocolError> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn f32(&mut self) -> Result<f32, ProtocolError> {
        let bytes = self.take(4)?;
        Ok(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn vec3(&mut self) -> Result<Vec3, ProtocolError> {
        Ok(Vec3::new(self.f32()?, self.f32()?, self.f32()?))
    }

    fn angle(&mut self) -> Result<QAngle, ProtocolError> {
        Ok(QAngle::new(self.f32()?, self.f32()?, self.f32()?))
    }

    fn string(&mut self) -> Result<String, ProtocolError> {
        let length = self.u16()? as usize;
        let bytes = self.take(length)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| ProtocolError::BadCount)
    }
}

/// Snapshot body flags: which parts of a player's state differ from the base.
const FLAG_ORIGIN: u8 = 1 << 0;
const FLAG_ANGLES: u8 = 1 << 1;
const FLAG_BUTTONS: u8 = 1 << 2;
const FLAG_VELOCITY: u8 = 1 << 3;
/// Every flag: what a full snapshot writes for each player.
const FLAG_FULL: u8 = FLAG_ORIGIN | FLAG_ANGLES | FLAG_BUTTONS | FLAG_VELOCITY;

/// Write the common header and leave the writer ready for a body.
fn begin(tag: PacketTag) -> Writer {
    let mut writer = Writer::with_capacity(64);
    writer.u32(MAGIC);
    writer.u8(VERSION);
    writer.u8(tag.to_u8());
    writer
}

/// Check the header, returning the tag.
fn check(bytes: &[u8]) -> Result<PacketTag, ProtocolError> {
    if bytes.len() > MAX_PACKET {
        return Err(ProtocolError::TooLarge);
    }
    let mut reader = Reader::new(bytes);
    if reader.u32()? != MAGIC {
        return Err(ProtocolError::BadMagic);
    }
    if reader.u8()? != VERSION {
        return Err(ProtocolError::BadVersion);
    }
    PacketTag::from_u8(reader.u8()?).ok_or(ProtocolError::BadTag)
}

// ---------------------------------------------------------------- connection

/// Encode the handshake a client starts with.
pub fn encode_connect() -> Vec<u8> {
    begin(PacketTag::Connect).bytes
}

/// Recognise the handshake packet.
pub fn decode_connect(bytes: &[u8]) -> Result<(), ProtocolError> {
    if check(bytes)? != PacketTag::Connect {
        return Err(ProtocolError::BadTag);
    }
    Ok(())
}

/// Encode the server's answer: the slot that is now the client's.
pub fn encode_connect_ok(player: PlayerId) -> Vec<u8> {
    let mut writer = begin(PacketTag::ConnectOk);
    writer.u8(player.0);
    writer.bytes
}

/// Read the slot a server handed out.
pub fn decode_connect_ok(bytes: &[u8]) -> Result<PlayerId, ProtocolError> {
    if check(bytes)? != PacketTag::ConnectOk {
        return Err(ProtocolError::BadTag);
    }
    let mut reader = Reader::new(bytes);
    reader.take(6)?;
    let slot = PlayerId(reader.u8()?);
    if !slot.is_valid() {
        return Err(ProtocolError::BadCount);
    }
    Ok(slot)
}

/// Encode the goodbye a client sends before it goes away.
pub fn encode_disconnect() -> Vec<u8> {
    begin(PacketTag::Disconnect).bytes
}

/// Recognise the goodbye packet.
pub fn decode_disconnect(bytes: &[u8]) -> Result<(), ProtocolError> {
    if check(bytes)? != PacketTag::Disconnect {
        return Err(ProtocolError::BadTag);
    }
    Ok(())
}

/// Encode a round-trip sample.
pub fn encode_ping(sent_ms: u32) -> Vec<u8> {
    let mut writer = begin(PacketTag::Ping);
    writer.u32(sent_ms);
    writer.bytes
}

/// Read the timestamp a ping carries.
pub fn decode_ping(bytes: &[u8]) -> Result<u32, ProtocolError> {
    if check(bytes)? != PacketTag::Ping {
        return Err(ProtocolError::BadTag);
    }
    let mut reader = Reader::new(bytes);
    reader.take(6)?;
    reader.u32()
}

/// Echo a round-trip sample back with its timestamp untouched.
pub fn encode_pong(sent_ms: u32) -> Vec<u8> {
    let mut writer = begin(PacketTag::Pong);
    writer.u32(sent_ms);
    writer.bytes
}

/// Read an echoed round-trip sample.
pub fn decode_pong(bytes: &[u8]) -> Result<u32, ProtocolError> {
    if check(bytes)? != PacketTag::Pong {
        return Err(ProtocolError::BadTag);
    }
    let mut reader = Reader::new(bytes);
    reader.take(6)?;
    reader.u32()
}

// ---------------------------------------------------------------- map sync

/// Encode the server telling a client which map it is running and its hash.
pub fn encode_server_info(map_name: &str, hash: u64, tickrate: f32) -> Vec<u8> {
    let mut writer = begin(PacketTag::ServerInfo);
    writer.string(truncate_bytes(map_name, MAX_MAP_NAME_BYTES));
    writer.u64(hash);
    writer.f32(tickrate);
    writer.bytes
}

/// Read the map name, hash and tickrate a server announced.
pub fn decode_server_info(bytes: &[u8]) -> Result<(String, u64, f32), ProtocolError> {
    if check(bytes)? != PacketTag::ServerInfo {
        return Err(ProtocolError::BadTag);
    }
    let mut reader = Reader::new(bytes);
    reader.take(6)?;
    Ok((reader.string()?, reader.u64()?, reader.f32()?))
}

/// Encode a client telling the server its display name.
///
/// Capped at [`MAX_NAME_BYTES`] bytes, the same limit the server enforces, so
/// that a client that wants to send a megabyte of "x" gets 32 of them in a
/// packet that fits rather than a `TooLarge` on decode. A name is text on a
/// nametag, not a buffer.
pub fn encode_client_info(name: &str) -> Vec<u8> {
    let mut writer = begin(PacketTag::ClientInfo);
    writer.string(&sanitize_name(name));
    writer.bytes
}

/// Read a client's display name.
pub fn decode_client_info(bytes: &[u8]) -> Result<String, ProtocolError> {
    if check(bytes)? != PacketTag::ClientInfo {
        return Err(ProtocolError::BadTag);
    }
    let mut reader = Reader::new(bytes);
    reader.take(6)?;
    reader.string()
}

/// Encode the roster of player names.
///
/// A roster has at most [`PlayerId::MAX_PLAYERS`] entries. Invalid or duplicate
/// slots are dropped rather than written: the receiver could not tell which
/// name belonged to whom, and a duplicate would make the roster's meaning
/// depend on packet order.
pub fn encode_player_names(names: &[(PlayerId, String)]) -> Vec<u8> {
    let mut seen = [false; PlayerId::MAX_PLAYERS];
    let mut entries: Vec<(PlayerId, String)> = Vec::new();
    for (id, name) in names {
        let index = id.index();
        if !id.is_valid() || seen[index] {
            continue;
        }
        seen[index] = true;
        entries.push((*id, sanitize_name(name)));
    }
    let mut writer = begin(PacketTag::PlayerNames);
    writer.u8(entries.len().min(u8::MAX as usize) as u8);
    for (id, name) in entries.iter().take(u8::MAX as usize) {
        writer.u8(id.0);
        writer.string(name);
    }
    writer.bytes
}

/// Read the roster of player names.
pub fn decode_player_names(bytes: &[u8]) -> Result<Vec<(PlayerId, String)>, ProtocolError> {
    if check(bytes)? != PacketTag::PlayerNames {
        return Err(ProtocolError::BadTag);
    }
    let mut reader = Reader::new(bytes);
    reader.take(6)?;
    let count = reader.u8()? as usize;
    if count > PlayerId::MAX_PLAYERS {
        return Err(ProtocolError::BadCount);
    }
    let mut out = Vec::with_capacity(count);
    let mut seen = [false; PlayerId::MAX_PLAYERS];
    for _ in 0..count {
        let id = PlayerId(reader.u8()?);
        if !id.is_valid() || seen[id.index()] {
            return Err(ProtocolError::BadCount);
        }
        seen[id.index()] = true;
        out.push((id, reader.string()?));
    }
    Ok(out)
}

// ------------------------------------------------------------------- command

/// One buffered command as it travels: its sequence, its input, and the frame
/// time it was produced with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BatchCmd {
    pub sequence: u32,
    pub dt: f32,
    pub cmd: UserCmd,
}

/// Most commands one packet carries.
pub const MAX_CMDS_IN_PACKET: usize = 8;

const COMMAND_HEADER: usize = 6;

/// Encode a command batch into `out`, wiping what was there.
///
/// The buffer is cleared first: the caller (client's scratch) reuses the same
/// `Vec`, and without the clear the packet grows on every call until it
/// exceeds `MAX_PACKET`.
pub fn encode_batch_into(
    out: &mut Vec<u8>,
    player: PlayerId,
    base_tick: u32,
    cmds: &[BatchCmd],
) -> Result<(), ProtocolError> {
    if cmds.is_empty() || cmds.len() > MAX_CMDS_IN_PACKET {
        return Err(ProtocolError::BadCount);
    }
    let mut writer = Writer {
        bytes: std::mem::take(out),
    };
    writer.bytes.clear();
    writer.u32(MAGIC);
    writer.u8(VERSION);
    writer.u8(PacketTag::Command.to_u8());
    writer.u8(player.0);
    writer.u32(base_tick);
    writer.u8(cmds.len() as u8);
    for entry in cmds {
        writer.u32(entry.sequence);
        writer.u32(entry.cmd.sequence);
        writer.u32(entry.cmd.buttons.0);
        writer.f32(entry.cmd.forwardmove);
        writer.f32(entry.cmd.sidemove);
        writer.f32(entry.cmd.upmove);
        writer.angle(entry.cmd.viewangles);
        writer.f32(entry.dt);
    }
    *out = writer.bytes;
    Ok(())
}

/// Encode a command packet: the client's input batch plus its acknowledgement.
pub fn encode_batch(
    player: PlayerId,
    base_tick: u32,
    cmds: &[BatchCmd],
) -> Result<Vec<u8>, ProtocolError> {
    if cmds.is_empty() || cmds.len() > MAX_CMDS_IN_PACKET {
        return Err(ProtocolError::BadCount);
    }
    let mut out = Vec::with_capacity(COMMAND_HEADER + 10 + cmds.len() * 44);
    encode_batch_into(&mut out, player, base_tick, cmds)?;
    Ok(out)
}

/// The parts of a command packet worth more than one number.
#[derive(Debug, PartialEq)]
pub struct CommandBatch {
    /// The player slot on the packet, which the server checks against the
    /// address it came from rather than trusting.
    pub player: PlayerId,
    /// The newest snapshot tick the client acknowledged.
    pub base_tick: u32,
    pub cmds: Vec<BatchCmd>,
}

/// Read the copies of the command packet that are accepted.
pub fn decode_batch(bytes: &[u8]) -> Result<CommandBatch, ProtocolError> {
    if check(bytes)? != PacketTag::Command {
        return Err(ProtocolError::BadTag);
    }
    let mut reader = Reader::new(bytes);
    reader.take(COMMAND_HEADER)?;
    let player = PlayerId(reader.u8()?);
    if !player.is_valid() {
        return Err(ProtocolError::BadCount);
    }
    let base_tick = reader.u32()?;
    let count = reader.u8()? as usize;
    if count == 0 || count > MAX_CMDS_IN_PACKET {
        return Err(ProtocolError::BadCount);
    }
    let mut cmds = Vec::with_capacity(count.min(MAX_PACKET / 44));
    for _ in 0..count {
        let sequence = reader.u32()?;
        let cmd_sequence = reader.u32()?;
        let buttons = reader.u32()?;
        let forwardmove = reader.f32()?;
        let sidemove = reader.f32()?;
        let upmove = reader.f32()?;
        let viewangles = reader.angle()?;
        let dt = reader.f32()?;
        cmds.push(BatchCmd {
            sequence,
            dt,
            cmd: UserCmd {
                buttons: crate::core::types::Buttons(buttons),
                forwardmove,
                sidemove,
                upmove,
                viewangles,
                sequence: cmd_sequence,
            },
        });
    }
    Ok(CommandBatch {
        player,
        base_tick,
        cmds,
    })
}

/// Encode a single command, for callers that still speak the old one-command
/// packet.
pub fn encode_command(player: PlayerId, cmd: &UserCmd) -> Vec<u8> {
    encode_batch(
        player,
        0,
        &[BatchCmd {
            // Not `cmd.sequence`: the batch sequence and the command's own
            // sequence are different numbers. A hand-built packet from a test
            // or a tool has `cmd.sequence == 0`, and a server expecting to
            // start at sequence 1 would throw it away as a duplicate.
            sequence: 1,
            dt: 0.0,
            cmd: *cmd,
        }],
    )
    .expect("a single command always fits")
}

/// Decode the first command of a packet, for the same hand-driven callers.
pub fn decode_command(bytes: &[u8]) -> Result<(PlayerId, UserCmd), ProtocolError> {
    let batch = decode_batch(bytes)?;
    let first = &batch.cmds[0];
    Ok((batch.player, first.cmd))
}

// ------------------------------------------------------------------ snapshot

/// Encode a full snapshot: every field of every player.
pub fn encode_snapshot(snapshot: &Snapshot) -> Vec<u8> {
    encode_snapshot_delta(snapshot, None)
}

/// Encode a snapshot, maybe relative to one the client already has, into `out`.
pub fn encode_snapshot_delta_into(out: &mut Vec<u8>, snapshot: &Snapshot, base: Option<&Snapshot>) {
    out.clear();
    let mut writer = Writer {
        bytes: std::mem::take(out),
    };
    writer.u32(MAGIC);
    writer.u8(VERSION);
    writer.u8(PacketTag::Snapshot.to_u8());
    writer.u8(snapshot.player.0);
    writer.u32(snapshot.tick);
    let base_tick = base.map(|b| b.tick).unwrap_or(0);
    writer.u32(base_tick);
    writer.u32(snapshot.ack);
    let count = snapshot.players.len().min(u8::MAX as usize) as u8;
    writer.u8(count);
    for state in snapshot.players.iter().take(u8::MAX as usize) {
        writer.u8(state.slot.0);
        writer.u32(state.tick);
        let flags = match base {
            None => FLAG_FULL,
            Some(base) => {
                base.players
                    .iter()
                    .find(|b| b.slot == state.slot)
                    .map_or(FLAG_FULL, |b| {
                        let mut flags = 0;
                        if b.origin != state.origin {
                            flags |= FLAG_ORIGIN;
                        }
                        if b.angles != state.angles {
                            flags |= FLAG_ANGLES;
                        }
                        if b.buttons != state.buttons {
                            flags |= FLAG_BUTTONS;
                        }
                        if b.velocity != state.velocity {
                            flags |= FLAG_VELOCITY;
                        }
                        flags
                    })
            }
        };
        writer.u8(flags);
        if flags & FLAG_ORIGIN != 0 {
            writer.vec3(state.origin);
        }
        if flags & FLAG_ANGLES != 0 {
            writer.angle(state.angles);
        }
        if flags & FLAG_BUTTONS != 0 {
            writer.u32(state.buttons);
        }
        if flags & FLAG_VELOCITY != 0 {
            writer.vec3(state.velocity);
        }
    }
    *out = writer.bytes;
}

/// Encode a snapshot, maybe relative to one the client already has.
pub fn encode_snapshot_delta(snapshot: &Snapshot, base: Option<&Snapshot>) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    encode_snapshot_delta_into(&mut out, snapshot, base);
    out
}

/// Decode a snapshot given whatever base the receiver still has.
pub fn decode_snapshot_with_base(
    bytes: &[u8],
    base: Option<&Snapshot>,
) -> Result<Snapshot, ProtocolError> {
    if check(bytes)? != PacketTag::Snapshot {
        return Err(ProtocolError::BadTag);
    }
    let mut reader = Reader::new(bytes);
    reader.take(6)?;
    let player = PlayerId(reader.u8()?);
    if !player.is_valid() {
        return Err(ProtocolError::BadCount);
    }
    let tick = reader.u32()?;
    let base_tick = reader.u32()?;
    let ack = reader.u32()?;
    let count = reader.u8()? as usize;

    let full = base_tick == 0;
    if !full && base.map_or(true, |b| b.tick != base_tick) {
        return Err(ProtocolError::LostBase);
    }
    if !full && count == 0 {
        return Err(ProtocolError::BadCount);
    }
    if count > PlayerId::MAX_PLAYERS {
        return Err(ProtocolError::BadCount);
    }

    let total = if full {
        count
    } else {
        base.map(|b| b.players.len()).unwrap_or(count)
    };
    let mut players = Vec::with_capacity(total.min(PlayerId::MAX_PLAYERS));
    let mut seen = [false; PlayerId::MAX_PLAYERS];

    if full {
        for _ in 0..count {
            let slot = PlayerId(reader.u8()?);
            if !slot.is_valid() || seen[slot.index()] {
                return Err(ProtocolError::BadCount);
            }
            seen[slot.index()] = true;
            let entry_tick = reader.u32()?;
            let flags = reader.u8()?;
            if flags != FLAG_FULL {
                return Err(ProtocolError::BadCount);
            }
            players.push(PlayerState {
                slot,
                origin: reader.vec3()?,
                angles: reader.angle()?,
                buttons: reader.u32()?,
                velocity: reader.vec3()?,
                tick: entry_tick,
            });
        }
    } else {
        let base = base.expect("checked above");
        players.extend_from_slice(&base.players);
        for _ in 0..count {
            let slot = PlayerId(reader.u8()?);
            if !slot.is_valid() || seen[slot.index()] {
                return Err(ProtocolError::BadCount);
            }
            seen[slot.index()] = true;
            let entry_tick = reader.u32()?;
            let flags = reader.u8()?;

            if let Some(found) = players.iter_mut().find(|s| s.slot == slot) {
                if flags & FLAG_ORIGIN != 0 {
                    found.origin = reader.vec3()?;
                }
                if flags & FLAG_ANGLES != 0 {
                    found.angles = reader.angle()?;
                }
                if flags & FLAG_BUTTONS != 0 {
                    found.buttons = reader.u32()?;
                }
                if flags & FLAG_VELOCITY != 0 {
                    found.velocity = reader.vec3()?;
                }
                found.tick = entry_tick;
            } else {
                if flags != FLAG_FULL {
                    return Err(ProtocolError::BadCount);
                }
                players.push(PlayerState {
                    slot,
                    origin: reader.vec3()?,
                    angles: reader.angle()?,
                    buttons: reader.u32()?,
                    velocity: reader.vec3()?,
                    tick: entry_tick,
                });
            }
        }
    }

    Ok(Snapshot {
        player,
        tick,
        ack,
        base: base_tick,
        players,
    })
}

/// Decode a full snapshot.
pub fn decode_snapshot(bytes: &[u8]) -> Result<Snapshot, ProtocolError> {
    if check(bytes).ok() == Some(PacketTag::Snapshot) && bytes.len() >= 15 {
        let base = u32::from_le_bytes([bytes[11], bytes[12], bytes[13], bytes[14]]);
        if base != 0 {
            if bytes.len() >= 20 && bytes[19] == 0 {
                return Err(ProtocolError::BadCount);
            }
            return Err(ProtocolError::NeedsBase);
        }
    }
    decode_snapshot_with_base(bytes, None)
}

/// The base tick a snapshot packet declares, or a checked error.
pub fn snapshot_base_tick(bytes: &[u8]) -> Result<u32, ProtocolError> {
    if check(bytes)? != PacketTag::Snapshot {
        return Err(ProtocolError::BadTag);
    }
    if bytes.len() < 15 {
        return Err(ProtocolError::Truncated);
    }
    Ok(u32::from_le_bytes([
        bytes[11], bytes[12], bytes[13], bytes[14],
    ]))
}

// ------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::Buttons;

    fn sample_cmd() -> UserCmd {
        UserCmd {
            buttons: Buttons(Buttons::IN_FORWARD | Buttons::IN_JUMP),
            forwardmove: 1.0,
            sidemove: -0.5,
            upmove: 0.0,
            viewangles: QAngle::new(-12.5, 133.25, 0.0),
            sequence: 4242,
        }
    }

    fn player(slot: u8) -> PlayerState {
        PlayerState {
            slot: PlayerId(slot),
            origin: Vec3::new(slot as f32 * 10.0, slot as f32 + 2.0, 1.0),
            angles: QAngle::new(slot as f32 * -3.0, slot as f32 * 133.0, 0.0),
            buttons: Buttons::IN_FORWARD,
            velocity: Vec3::new(100.0, 0.0, -8.0),
            tick: 900,
        }
    }

    fn sample_snapshot() -> Snapshot {
        Snapshot {
            player: PlayerId(2),
            tick: 900,
            ack: 4242,
            base: 0,
            players: vec![player(0), player(1), player(2)],
        }
    }

    #[test]
    fn a_command_survives_a_round_trip() {
        let cmd = sample_cmd();
        let bytes = encode_command(PlayerId(1), &cmd);
        let (player_id, decoded) = decode_command(&bytes).expect("should decode");
        assert_eq!(player_id, PlayerId(1));
        assert_eq!(decoded, cmd);
    }

    #[test]
    fn a_batch_survives_a_round_trip_with_its_dt() {
        let cmd = sample_cmd();
        let batch = [
            BatchCmd {
                sequence: 10,
                dt: 1.0 / TICKRATE,
                cmd,
            },
            BatchCmd {
                sequence: 11,
                dt: 2.0 / TICKRATE,
                cmd: UserCmd::default(),
            },
        ];
        let bytes = encode_batch(PlayerId(3), 901, &batch).expect("encode");
        let decoded = decode_batch(&bytes).expect("decode");
        assert_eq!(decoded.player, PlayerId(3));
        assert_eq!(decoded.base_tick, 901);
        assert_eq!(decoded.cmds.len(), 2);
        assert_eq!(decoded.cmds[0], batch[0]);
        assert_eq!(decoded.cmds[1].sequence, 11);
        assert_eq!(decoded.cmds[1].cmd.sequence, 0);
        assert_eq!(decoded.cmds[1].dt, 2.0 / TICKRATE);
    }

    #[test]
    fn an_empty_or_overfull_batch_is_refused() {
        let batch: [BatchCmd; 0] = [];
        assert_eq!(
            encode_batch(PlayerId(0), 0, &batch),
            Err(ProtocolError::BadCount)
        );
        let too_many: Vec<BatchCmd> = (0..MAX_CMDS_IN_PACKET + 1)
            .map(|i| BatchCmd {
                sequence: i as u32,
                dt: 0.0,
                cmd: UserCmd::default(),
            })
            .collect();
        assert_eq!(
            encode_batch(PlayerId(0), 0, &too_many),
            Err(ProtocolError::BadCount)
        );
    }

    #[test]
    fn a_batch_larger_than_the_limit_is_refused_on_decode() {
        let mut writer = Writer { bytes: Vec::new() };
        writer.u32(MAGIC);
        writer.u8(VERSION);
        writer.u8(PacketTag::Command.to_u8());
        writer.u8(0);
        writer.u32(0);
        writer.u8(MAX_CMDS_IN_PACKET as u8 + 1);
        let bytes = writer.bytes;
        assert_eq!(decode_batch(&bytes), Err(ProtocolError::BadCount));
    }

    #[test]
    fn a_connect_ok_names_a_valid_slot() {
        assert_eq!(
            decode_connect_ok(&encode_connect_ok(PlayerId(2))).unwrap(),
            PlayerId(2)
        );
        let mut writer = Writer {
            bytes: begin(PacketTag::ConnectOk).bytes,
        };
        writer.u8(200);
        assert_eq!(
            decode_connect_ok(&writer.bytes),
            Err(ProtocolError::BadCount)
        );
    }

    #[test]
    fn a_full_snapshot_survives_a_round_trip() {
        let snapshot = sample_snapshot();
        let bytes = encode_snapshot(&snapshot);
        assert_eq!(decode_snapshot(&bytes).expect("should decode"), snapshot);
    }

    #[test]
    fn an_empty_world_still_round_trips() {
        let snapshot = Snapshot {
            player: PlayerId(0),
            tick: 1,
            ack: 0,
            base: 0,
            players: Vec::new(),
        };
        assert_eq!(
            decode_snapshot(&encode_snapshot(&snapshot)).unwrap(),
            snapshot
        );
    }

    #[test]
    fn the_packet_carries_the_magic_and_the_version() {
        let bytes = encode_command(PlayerId(0), &sample_cmd());
        assert_eq!(&bytes[0..4], &MAGIC.to_le_bytes());
        assert_eq!(bytes[4], VERSION);
    }

    #[test]
    fn every_packet_fits_a_single_datagram() {
        let command = encode_command(PlayerId(0), &sample_cmd());
        assert!(
            command.len() < MAX_PACKET,
            "command {} bytes",
            command.len()
        );
        let mut full = sample_snapshot();
        full.players = (0..PlayerId::MAX_PLAYERS)
            .map(|i| player(i as u8))
            .collect();
        let snapshot = encode_snapshot(&full);
        assert!(
            snapshot.len() < MAX_PACKET,
            "full snapshot is {} bytes, over the datagram limit",
            snapshot.len()
        );
        let batch: Vec<BatchCmd> = (0..MAX_CMDS_IN_PACKET)
            .map(|i| BatchCmd {
                sequence: i as u32,
                dt: 0.0,
                cmd: sample_cmd(),
            })
            .collect();
        let packet = encode_batch(PlayerId(0), 0, &batch).expect("encode");
        assert!(
            packet.len() < MAX_PACKET,
            "full batch is {} bytes, over the datagram limit",
            packet.len()
        );
    }

    #[test]
    fn a_packet_of_the_wrong_length_is_rejected_rather_than_read_past_the_end() {
        let bytes = encode_command(PlayerId(1), &sample_cmd());
        for cut in 0..bytes.len() {
            let result = decode_command(&bytes[..cut]);
            assert!(result.is_err(), "a {cut} byte command decoded");
        }
    }

    #[test]
    fn trailing_garbage_is_ignored_rather_than_rejected() {
        let mut bytes = encode_command(PlayerId(1), &sample_cmd());
        bytes.extend_from_slice(&[0xff; 16]);
        let (_, decoded) = decode_command(&bytes).expect("extra bytes should not matter");
        assert_eq!(decoded, sample_cmd());
    }

    #[test]
    fn a_stray_datagram_is_rejected_by_its_magic() {
        assert_eq!(decode_command(b"hello"), Err(ProtocolError::BadMagic));
        assert_eq!(decode_command(b"ab"), Err(ProtocolError::Truncated));
        let mut bytes = vec![0u8; 32];
        bytes[0..4].copy_from_slice(b"PING");
        assert_eq!(decode_command(&bytes), Err(ProtocolError::BadMagic));
        assert_eq!(decode_snapshot(&bytes), Err(ProtocolError::BadMagic));
        assert_eq!(decode_snapshot(b"PING"), Err(ProtocolError::BadMagic));
    }

    #[test]
    fn a_packet_from_another_version_is_refused() {
        let mut bytes = encode_command(PlayerId(0), &sample_cmd());
        bytes[4] = VERSION + 1;
        assert_eq!(decode_command(&bytes), Err(ProtocolError::BadVersion));
    }

    #[test]
    fn a_packet_of_the_other_kind_is_not_read_as_this_one() {
        let snapshot = encode_snapshot(&sample_snapshot());
        assert_eq!(decode_command(&snapshot), Err(ProtocolError::BadTag));
        let command = encode_command(PlayerId(0), &sample_cmd());
        assert_eq!(decode_snapshot(&command), Err(ProtocolError::BadTag));
        assert_eq!(
            decode_connect_ok(&encode_connect()),
            Err(ProtocolError::BadTag)
        );
    }

    #[test]
    fn an_unknown_tag_is_refused() {
        let mut bytes = encode_command(PlayerId(0), &sample_cmd());
        bytes[5] = 99;
        assert_eq!(decode_command(&bytes), Err(ProtocolError::BadTag));
    }

    #[test]
    fn an_oversized_buffer_is_refused_before_anything_else() {
        assert_eq!(
            decode_command(&vec![0u8; MAX_PACKET + 1]),
            Err(ProtocolError::TooLarge)
        );
    }

    #[test]
    fn a_player_count_larger_than_the_data_is_caught() {
        let mut writer = Writer { bytes: Vec::new() };
        writer.u32(MAGIC);
        writer.u8(VERSION);
        writer.u8(PacketTag::Snapshot.to_u8());
        writer.u8(0);
        writer.u32(1);
        writer.u32(0);
        writer.u32(0);
        writer.u8(200);
        let bytes = writer.bytes;
        assert_eq!(decode_snapshot(&bytes), Err(ProtocolError::BadCount));
    }

    #[test]
    fn state_is_found_by_slot_not_by_position() {
        let snapshot = Snapshot {
            player: PlayerId(5),
            tick: 7,
            ack: 0,
            base: 0,
            players: vec![player(0), player(5)],
        };
        let decoded = decode_snapshot(&encode_snapshot(&snapshot)).unwrap();
        assert_eq!(decoded.state_of(5).unwrap(), player(5));
        assert!(decoded.state_of(3).is_none(), "the hole stays a hole");
    }

    #[test]
    fn a_delta_only_carries_what_changed() {
        let tick = 100;
        let base = Snapshot {
            player: PlayerId(0),
            tick,
            ack: 0,
            base: 0,
            players: vec![player(0), player(1)],
        };
        let mut next = base.clone();
        next.tick = tick + 1;
        next.base = tick;
        next.players[0].tick = tick + 1;
        next.players[0].velocity = Vec3::new(200.0, 0.0, -8.0);

        let bytes = encode_snapshot_delta(&next, Some(&base));
        assert_eq!(
            bytes.len(),
            20 + 6 * base.players.len() + 12,
            "only the changed field should be on the wire"
        );

        let decoded = decode_snapshot_with_base(&bytes, Some(&base)).expect("apply");
        assert_eq!(decoded, next);
        assert_eq!(decoded.state_of(1).unwrap(), player(1));
    }

    #[test]
    fn a_delta_covers_a_player_the_base_did_not_have() {
        let base = Snapshot {
            player: PlayerId(0),
            tick: 10,
            ack: 0,
            base: 0,
            players: vec![player(0)],
        };
        let joined = Snapshot {
            player: PlayerId(0),
            tick: 11,
            ack: 0,
            base: 10,
            players: vec![player(0), player(1)],
        };
        let decoded =
            decode_snapshot_with_base(&encode_snapshot_delta(&joined, Some(&base)), Some(&base))
                .expect("a new player is a full entry");
        assert_eq!(decoded, joined);
    }

    #[test]
    fn a_delta_whose_base_is_missing_is_refused() {
        let base = sample_snapshot();
        let mut next = base.clone();
        next.tick += 1;
        let bytes = encode_snapshot_delta(&next, Some(&base));
        let wrong = Snapshot {
            player: base.player,
            tick: base.tick - 1,
            ack: 0,
            base: 0,
            players: base.players.clone(),
        };
        assert_eq!(
            decode_snapshot_with_base(&bytes, Some(&wrong)),
            Err(ProtocolError::LostBase)
        );
        assert_eq!(
            decode_snapshot_with_base(&bytes, None),
            Err(ProtocolError::LostBase)
        );
    }

    #[test]
    fn a_false_base_tick_is_caught() {
        let base = sample_snapshot();
        let mut bytes = encode_snapshot_delta(&base, Some(&base));
        bytes[11..15].copy_from_slice(&99u32.to_le_bytes());
        assert_eq!(
            decode_snapshot_with_base(&bytes, Some(&base)),
            Err(ProtocolError::LostBase)
        );
    }

    #[test]
    fn full_snapshots_are_full() {
        let base = sample_snapshot();
        let mut next = base.clone();
        next.tick += 1;
        let decoded = decode_snapshot_with_base(&encode_snapshot_delta(&next, None), None)
            .expect("full without a base");
        assert_eq!(decoded.base, 0);
        assert_eq!(decoded, next);
        assert_eq!(decode_snapshot(&encode_snapshot(&base)).unwrap(), base);
    }

    #[test]
    fn a_delta_without_a_body_is_refused() {
        let mut writer = Writer { bytes: Vec::new() };
        writer.u32(MAGIC);
        writer.u8(VERSION);
        writer.u8(PacketTag::Snapshot.to_u8());
        writer.u8(0);
        writer.u32(1);
        writer.u32(1);
        writer.u32(0);
        writer.u8(0);
        let bytes = writer.bytes;
        assert_eq!(decode_snapshot(&bytes), Err(ProtocolError::BadCount));
    }

    #[test]
    fn decode_snapshot_refuses_a_delta_it_cannot_apply() {
        let base = sample_snapshot();
        let mut next = base.clone();
        next.tick += 1;
        next.base = base.tick;
        let bytes = encode_snapshot_delta(&next, Some(&base));
        assert_eq!(decode_snapshot(&bytes), Err(ProtocolError::NeedsBase));
    }

    #[test]
    fn a_tick_of_zero_does_not_read_as_a_delta() {
        let snapshot = sample_snapshot();
        let zero = Snapshot {
            tick: 0,
            ..sample_snapshot()
        };
        assert_eq!(decode_snapshot(&encode_snapshot(&zero)).unwrap(), zero);
        assert_eq!(
            decode_snapshot(&encode_snapshot(&snapshot)).unwrap(),
            snapshot
        );
    }

    #[test]
    fn pings_travel_untouched() {
        assert_eq!(decode_ping(&encode_ping(123_456)).unwrap(), 123_456);
        assert_eq!(decode_pong(&encode_pong(123_456)).unwrap(), 123_456);
        assert!(decode_pong(&encode_ping(1)).is_err());
    }

    #[test]
    fn the_error_messages_say_what_went_wrong() {
        assert_eq!(
            ProtocolError::BadMagic.to_string(),
            "not a Real Engine packet"
        );
        assert_eq!(ProtocolError::Truncated.to_string(), "packet ended early");
        assert!(format!("{}", ProtocolError::TooLarge).contains("too large"));
        assert!(format!("{}", ProtocolError::NeedsBase).contains("base"));
        assert!(format!("{}", ProtocolError::LostBase).contains("full"));
        assert!(format!("{}", ProtocolError::BadCount).contains("counter"));
    }

    #[test]
    fn the_tickrate_matches_the_single_player_loop() {
        assert_eq!(TICKRATE, 66.0);
    }

    // ---------------------------------------------- version 4: hints and names

    #[test]
    fn the_map_hash_is_stable_and_different_for_different_data() {
        assert_eq!(fnv1a_hash(b"hello"), fnv1a_hash(b"hello"));
        assert_ne!(fnv1a_hash(b"hello"), fnv1a_hash(b"world"));
        assert_eq!(fnv1a_hash(b""), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn a_server_info_packet_survives_a_round_trip() {
        let bytes = encode_server_info("test_hall", 0xdead_beef_1234_5678, 66.0);
        let (name, hash, tickrate) = decode_server_info(&bytes).expect("decode");
        assert_eq!(name, "test_hall");
        assert_eq!(hash, 0xdead_beef_1234_5678);
        assert_eq!(tickrate, 66.0);
    }

    #[test]
    fn a_client_info_packet_carries_the_name() {
        let bytes = encode_client_info("Player One");
        let name = decode_client_info(&bytes).expect("decode");
        assert_eq!(name, "Player One");
    }

    #[test]
    fn a_roster_slot_has_to_be_a_real_player_and_appears_once() {
        let mut writer = Writer {
            bytes: begin(PacketTag::PlayerNames).bytes,
        };
        writer.u8(2);
        writer.u8(0);
        writer.string("Alice");
        writer.u8(0);
        writer.string("Alice again");
        assert_eq!(
            decode_player_names(&writer.bytes),
            Err(ProtocolError::BadCount),
            "a duplicate slot has no defined meaning"
        );

        let mut writer = Writer {
            bytes: begin(PacketTag::PlayerNames).bytes,
        };
        writer.u8(1);
        writer.u8(200);
        writer.string("nobody");
        assert_eq!(
            decode_player_names(&writer.bytes),
            Err(ProtocolError::BadCount)
        );
    }

    #[test]
    fn a_roster_larger_than_the_player_limit_is_refused() {
        let mut writer = Writer {
            bytes: begin(PacketTag::PlayerNames).bytes,
        };
        writer.u8(PlayerId::MAX_PLAYERS as u8 + 1);
        assert_eq!(
            decode_player_names(&writer.bytes),
            Err(ProtocolError::BadCount)
        );
    }

    #[test]
    fn a_name_is_cut_on_a_character_boundary() {
        // 20 Cyrillic characters are 40 bytes. A byte cap of 32 must yield 16
        // whole characters, not a half-encoded one the receiver rejects.
        let name = "я".repeat(20);
        let bytes = encode_client_info(&name);
        let decoded = decode_client_info(&bytes).expect("decode");
        assert_eq!(decoded, "я".repeat(16));
        assert!(decoded.len() <= MAX_NAME_BYTES);
    }

    #[test]
    fn a_name_with_control_characters_is_cleaned_before_it_travels() {
        let bytes = encode_client_info("  Al\x1b[2Jice\n  ");
        let decoded = decode_client_info(&bytes).expect("decode");
        assert_eq!(decoded, "Al[2Jice");
        assert_eq!(sanitize_name("   "), "");
        assert_eq!(sanitize_name(" Bob "), "Bob");
    }

    #[test]
    fn player_names_survive_a_round_trip() {
        let names = vec![
            (PlayerId(0), "Alice".to_string()),
            (PlayerId(2), "Bob".to_string()),
        ];
        let bytes = encode_player_names(&names);
        assert_eq!(decode_player_names(&bytes).expect("decode"), names);
    }

    #[test]
    fn a_name_that_is_too_long_is_truncated_rather_than_overflowing() {
        // A name is text on a nametag, not a buffer: the packet has to fit in
        // one datagram whatever the caller asks to send, so the writer caps the
        // string rather than building a packet the receiver would refuse.
        let huge = "x".repeat(70_000);
        let bytes = encode_client_info(&huge);
        assert!(
            bytes.len() <= MAX_PACKET,
            "{} bytes over the datagram limit",
            bytes.len()
        );
        let name = decode_client_info(&bytes).expect("decode");
        assert_eq!(
            name.chars().count(),
            32,
            "the name should be capped, not the packet refused"
        );
    }

    #[test]
    fn a_packet_from_the_old_version_is_refused() {
        // A client that still says VERSION = 3 must be turned away by the
        // header check, not decoded as if the layout were unchanged.
        let mut bytes = encode_command(PlayerId(0), &sample_cmd());
        bytes[4] = 3;
        assert_eq!(decode_command(&bytes), Err(ProtocolError::BadVersion));
    }
}

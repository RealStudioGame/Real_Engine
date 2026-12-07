//! Networking: the wire protocol and the two halves of a networked game.
//!
//! | Source        | Real Engine                    |
//! |---------------|--------------------------------|
//! | `engine.dll`  | the process that owns the loop |
//! | `client.dll`  | [`client::GameClient`]         |
//! | `server.dll`  | [`server::GameServer`]         |
//!
//! The split matters because the two halves must not trust each other. The
//! server owns the world and decides what happened; the client predicts so the
//! view feels local and reconciles against the server afterwards. Keeping the
//! protocol in [`protocol`] means the two can be built as separate DLLs and
//! still agree on the bytes.
//!
//! # What a connection looks like now
//!
//! A client sends [`PacketTag::Connect`] until the server answers
//! [`PacketTag::ConnectOk`] with its slot — the slot is the server's decision,
//! never the client's claim. Input then travels as numbered batches, each
//! command with its own frame time, and each batch acknowledges the newest
//! snapshot the client has applied. The server answers with snapshots that are
//! deltas against that acknowledgement, so a quiet round sends bytes, not
//! worlds. Every round trip is measured by a real [`PacketTag::Ping`].
//!
//! A datagram from an address that never shook hands is not a player: the old
//! register-on-anything rule is what let a port scan become sixteen ghosts.
//!
//! # Where the map travels, and why
//!
//! Not on these datagrams. A map file is the one payload where order and
//! completeness matter precisely because it is fetched once and used forever -
//! the shape a datagram protocol is worst at - so it moves over a small
//! hand-rolled HTTP/1.1 channel on [`http`] instead: the server answers
//! `GET /map/<name>`, the client verifies the FNV-1a hash `ServerInfo`
//! announced before anything is written to disk, and the UDP protocol spends
//! its bytes on state that is discardable by design.

pub mod client;
pub mod http;
pub mod protocol;
pub mod server;

pub use client::{Connection, GameClient};
pub use protocol::{BatchCmd, PlayerState, ProtocolError, Snapshot, TICKRATE};
pub use server::{GameServer, DEFAULT_PORT};

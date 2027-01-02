//! What the reader and the web server agree on. The JSON is described in `docs/API.md`.
//!
//! The reader looks at DMXP once per interval and keeps the result. The web server only hands out
//! what the reader has, so the number of open browsers makes no difference to DMXP.

use std::sync::Arc;

use serde::Serialize;

/// How many readings are kept per channel: 15 minutes at the normal interval.
pub const HISTORY: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The latest reading worked.
    Ok,
    /// There is no such region yet.
    Waiting,
    /// The latest reading failed. Everything else is from the last one that worked.
    Unreachable,
}

/// The answer to `GET /api/state`.
#[derive(Clone, Debug, Serialize)]
pub struct State {
    pub region: String,
    pub status: Status,
    /// Why `status` isn't `Ok`, for people to read.
    pub problem: Option<String>,
    /// When the numbers below were read, in ms since 1970. `None` if never.
    pub read_at_ms: Option<u64>,
    pub interval_s: u64,
    /// Whether the operator allows channels to be grown from here.
    pub changes: bool,
    /// Whether the operator allows message contents to be shown.
    pub contents: bool,
    /// Bytes of the region.
    pub size: u64,
    /// Of those, in use: the tables, the rings, old rings and gaps.
    pub used: u64,
    pub channels: Vec<Channel>,
    pub programs: Vec<Program>,
    pub store: Store,
    /// Newest first, at most 50.
    pub events: Vec<Event>,
}

/// Rates are per second, and `None` until there are two readings.
#[derive(Clone, Debug, Serialize)]
pub struct Channel {
    pub id: u32,
    /// The name that it has in the region, or else the one in the names file. Any text.
    pub name: Option<String>,
    /// Slots of the current ring. After a growth `tail - head` can be more for a while.
    pub capacity: u64,
    /// Of the waiting messages, those still in the ring from before the last growth. The others
    /// are in the current ring.
    pub in_old_ring: u64,
    /// Messages received and sent since the channel was created.
    pub head: u64,
    pub tail: u64,
    pub sent_rate: Option<f64>,
    pub received_rate: Option<f64>,
    /// Sent minus received per second, over the last 8 intervals (or as many as there are).
    pub net_rate: f64,
    /// How many more messages wait than 8 intervals ago (or at the oldest reading).
    pub grew_by: i64,
    /// Nothing was sent or received during the last 4 intervals (or as many as there are).
    pub quiet: bool,
    pub lost: u64,
    pub repaired: u64,
    pub corrupt: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Life {
    Alive,
    Dead,
    /// DMXP can't tell.
    Unknown,
}

/// A process that has the region open. The WebUI leaves itself out.
#[derive(Clone, Debug, Serialize)]
pub struct Program {
    pub pid: u32,
    /// `None` if the system doesn't tell.
    pub name: Option<String>,
    pub state: Life,
    /// When it opened the region.
    pub started_ms: u64,
    pub sends: Vec<u32>,
    pub receives: Vec<u32>,
}

/// The store for messages over 921 bytes.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Store {
    /// Bytes per chunk.
    pub chunk: u64,
    pub max: Option<u32>,
    pub live: u32,
    pub sealed: u32,
    pub used: u64,
    pub unread: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    Joined,
    Left,
    Crashed,
    Full,
    Lost,
    Repaired,
    Grown,
    Created,
    Removed,
}

/// Something that changed between two readings.
#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub at_ms: u64,
    pub kind: EventKind,
    pub text: String,
    pub channel: Option<u32>,
}

/// One past reading of a channel: time in ms, waiting, sent and received per second.
pub type Reading = (u64, u64, Option<f64>, Option<f64>);

/// The answer to `GET /api/channels/{id}/history`, oldest first, at most [`HISTORY`].
#[derive(Clone, Debug, Serialize)]
pub struct History {
    pub readings: Vec<Reading>,
}

/// The answer to `GET /api/channels/{id}/next`. Looking doesn't take the message.
#[derive(Clone, Debug, Serialize)]
pub struct NextMessage {
    /// `None` if nothing is ready.
    pub message: Option<Peeked>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Peeked {
    /// Bytes of the whole message.
    pub size: u64,
    pub message_type: u32,
    pub sender_pid: u32,
    /// Its beginning, at most 4 KB: as text if most of it is text, else in hex.
    pub text: String,
    pub is_hex: bool,
    /// Bytes of `text` that aren't text are written as `\x00`.
    pub is_escaped: bool,
    pub is_cut: bool,
}

/// The answer to `POST /api/channels/{id}/grow`.
#[derive(Clone, Debug, Serialize)]
pub struct Grown {
    /// Slots that the channel has now.
    pub capacity: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 404
    NotFound(String),
    /// 403: the operator hasn't allowed this.
    NotAllowed(String),
    /// 400
    Invalid(String),
    /// 409: possible later.
    Conflict(String),
    /// 503: DMXP can't be reached, or failed.
    Unavailable(String),
}

/// Where the web server gets its answers. Every method may be called from any thread.
pub trait Source: Send + Sync {
    /// Never touches DMXP.
    fn state(&self) -> Arc<State>;
    /// Never touches DMXP.
    fn history(&self, channel: u32) -> Result<History, Refusal>;
    /// Refuses unless contents are allowed.
    fn next_message(&self, channel: u32) -> Result<NextMessage, Refusal>;
    /// Refuses unless changes are allowed.
    fn grow(&self, channel: u32, capacity: u64) -> Result<Grown, Refusal>;
}

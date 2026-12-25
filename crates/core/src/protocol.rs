//! Wire protocol. Every TLS connection starts with one [`Open`] frame from the
//! client and one [`Reply`] from the server; what follows depends on the kind.
use crate::sysinfo::SystemInfo;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Raised on every incompatible change. Both devices must run the same one.
pub const PROTOCOL_VERSION: u32 = 6;

/// Upper bound of one JSON frame, so a peer cannot make us allocate freely.
pub const MAX_FRAME: u32 = 64 * 1024;

/// Upper bound of one throughput run.
pub const MAX_PROBE_BYTES: u64 = 1 << 30;

pub const HEARTBEAT: Duration = Duration::from_secs(3);
/// Silence after which the other side is considered gone.
pub const HEARTBEAT_LIMIT: Duration = Duration::from_secs(12);

#[derive(Debug, Serialize, Deserialize)]
pub struct Open {
    pub version: u32,
    pub kind: OpenKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OpenKind {
    /// Ask for the peer's name and hardware.
    Info,
    /// The server echoes 64-byte messages until the client closes.
    Echo,
    /// The client sends this many bytes, the server answers with one byte.
    Upload { bytes: u64 },
    /// The server sends this many bytes.
    Download { bytes: u64 },
    /// Start an AI worker. It lives as long as this connection, on which both
    /// sides send one heartbeat byte every [`HEARTBEAT`].
    Worker { engine: String },
    /// Raw bytes to and from a running worker.
    Tunnel { worker: u64 },
    /// Run a program on one file. After `Ok` the client sends the input. The
    /// server sends `Running` every [`HEARTBEAT`], then `Done` and the output,
    /// or `Failed`.
    Job(Job),
    /// Run a command line in a copy of a project. After `Ok` the client sends
    /// a [`FileInfo`] per file, the server answers with `Need` until an empty
    /// one, and the client sends the content of those files. Then come `Output`
    /// with raw bytes, one `Exit`, `File` with raw bytes for each change, and
    /// `Ok`. The server may send `Running` between any of its messages.
    Run(Run),
    /// List the background tasks.
    Tasks,
    /// Follow a background task to its end, then receive its files as with
    /// `Run`. After the last `Ok` the client confirms with one byte.
    Result { task: String },
    /// End a background task, or drop the result of a finished one.
    Cancel { task: String },
    /// Stays open while both programs run. Both sides send [`Note`] frames.
    Link,
    /// Answers [`Note::Reverse`]. After `Ok` the roles swap: the server sends
    /// the next `Open`.
    Reverse { token: u64 },
    /// Synchronize a shared folder, see the crate `usync-sync`.
    Sync { folder: String },
    /// New clipboard content. After `Ok` the client sends it.
    Clip { kind: ClipKind, bytes: u64 },
    /// Files for the inbox. After `Ok` the client sends for each a [`FileInfo`]
    /// without hash, the content and the hash as a string. Then the server
    /// answers `Ok`.
    Files { name: String, count: u32, bytes: u64 },
    /// Needs the same permission as running commands.
    Power(Power),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Power {
    Sleep,
    Restart,
    Shutdown,
}

/// Messages on the link between two running programs. The sender of a note
/// expects no answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Note {
    /// Sent every [`HEARTBEAT`], so it also shows that the other side lives.
    Stats(Box<Stats>),
    /// Please connect to me with `OpenKind::Reverse`. A PC whose firewall lets
    /// nobody in can be reached this way.
    Reverse { token: u64 },
    /// Would you like to share this folder with me?
    Offer(Offer),
    /// Answer to an offer.
    Answer { folder: String, accepted: bool },
    /// This folder is no longer shared.
    Gone { folder: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub name: String,
    pub app_version: String,
    pub system: SystemInfo,
    /// Whether the other PC may run commands here.
    pub commands: bool,
    pub clipboard: bool,
    pub receive: bool,
    /// Addresses of the network cards, for waking this PC up.
    pub macs: Vec<[u8; 6]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    /// 32 hex digits.
    pub folder: String,
    pub name: String,
    /// From the point of view of the one who offers.
    pub mode: Mode,
    pub files: u64,
    pub bytes: u64,
}

/// Which way changes in a shared folder go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Both,
    /// Only from this PC to the other one.
    Send,
    /// Only from the other PC to this one.
    Receive,
}

impl Mode {
    /// The same folder seen from the other PC.
    pub fn flip(self) -> Self {
        match self {
            Mode::Both => Mode::Both,
            Mode::Send => Mode::Receive,
            Mode::Receive => Mode::Send,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipKind {
    /// UTF-8.
    Text,
    /// A device independent bitmap, compressed with LZ4.
    Image,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub id: String,
    /// Shortened command line.
    pub line: String,
    pub state: TaskState,
    /// Seconds since it was started.
    pub age: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum TaskState {
    Running,
    Finished { code: i32 },
    /// The agent or the PC was stopped while the task ran.
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// 32 hex digits that stay the same for one folder of one PC.
    pub project: String,
    pub line: String,
    pub files: u32,
    /// Files or folders to send back even if they are ignored.
    pub get: Vec<String>,
    /// Answer with `Task` once the files are there, and go on without the client.
    pub background: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    /// Relative, with forward slashes.
    pub path: String,
    pub size: u64,
    /// BLAKE3 in hex.
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// Name of a program the other PC has allowed.
    pub program: String,
    /// `{in}` and `{out}` stand for the files. The single argument
    /// `{fast-h264}` lets the PC choose its fastest way to convert a video.
    pub args: Vec<String>,
    pub input_bytes: u64,
    pub input_ext: String,
    pub output_ext: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Ok,
    Info { name: String, app_version: String, system: SystemInfo },
    Worker { id: u64 },
    Running,
    Done { bytes: u64 },
    Failed(String),
    /// Numbers of files in the order the client listed them.
    Need(Vec<u32>),
    Output { bytes: u64 },
    Exit { code: i32 },
    File(FileInfo),
    Task { id: String },
    Tasks(Vec<TaskInfo>),
    Error(String),
}

/// Pairing messages, in the order they are sent.
#[derive(Debug, Serialize, Deserialize)]
pub enum PairMessage {
    /// Initiator: hash that fixes its nonce before it sees the responder's.
    Commit { version: u32, commitment: [u8; 32] },
    /// Responder.
    Nonce { version: u32, nonce: [u8; 32] },
    /// Initiator: opens the commitment.
    Reveal { nonce: [u8; 32] },
    /// Both, after the user has compared the codes.
    Decision { accept: bool, name: String, port: u16 },
}

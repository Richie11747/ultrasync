//! Wire protocol. Every TLS connection starts with one [`Open`] frame from the
//! client and one [`Reply`] from the server; what follows depends on the kind.
use crate::sysinfo::SystemInfo;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Raised on every incompatible change. Both devices must run the same one.
pub const PROTOCOL_VERSION: u32 = 4;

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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// 32 hex digits that stay the same for one folder of one PC.
    pub project: String,
    pub line: String,
    pub files: u32,
    /// Files or folders to send back even if they are ignored.
    pub get: Vec<String>,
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

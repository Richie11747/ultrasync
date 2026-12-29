//! Wire protocol. Every TLS connection starts with one [`Open`] frame from the
//! client and one [`Reply`] from the server; what follows depends on the kind.
use crate::sysinfo::SystemInfo;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Raised on every incompatible change. Both devices must run the same one.
pub const PROTOCOL_VERSION: u32 = 10;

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
    /// Ask a shift to stop its work and pack what it has.
    Finish { task: String },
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
    /// The login for Claude Code there. Empty removes it. Needs the same permission.
    Token { token: String },
    /// A program for a silent PC, for example Node. Goes on like `Run` until the
    /// files are there, and then comes another `Ok`.
    Tool { key: String, files: u32 },
    /// A new version for a silent PC. After `Ok` the client sends the program,
    /// and then comes another `Ok`. Understood also when the versions of the
    /// protocol differ, because it is the way out of that. So it must not change.
    Update { signed: Signed, bytes: u64 },
}

/// A program with the signature of the PC that sends it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signed {
    pub version: String,
    pub certificate: Vec<u8>,
    pub signature: Vec<u8>,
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
    /// Whether the other PC may run commands here. Version 0.6 called it `commands`,
    /// and what we remember of a PC has to outlive an update.
    #[serde(alias = "commands")]
    pub helper: bool,
    pub clipboard: bool,
    /// Addresses of the network cards, for waking this PC up.
    pub macs: Vec<[u8; 6]>,
    /// Nobody uses this PC. It works, sleeps and wakes up as its owner needs.
    #[serde(default)]
    pub silent: bool,
    /// There is a login for Claude Code.
    #[serde(default)]
    pub claude: bool,
    /// Programs that a silent PC has got, see `OpenKind::Tool`.
    #[serde(default)]
    pub tools: Vec<String>,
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
    /// Another task has its turn.
    Queued,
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
    /// Number for a task that goes on without the client. The answer is then
    /// `Ok` once the files are there and it runs or waits for its turn.
    pub task: Option<String>,
    /// The files are a packed shift of Claude Code instead of a project, and
    /// `line` is only its title.
    pub shift: bool,
    /// Commands to run instead of `line`, which is then only a title. Without a
    /// `task`, a [`Reply::Step`] comes for each as soon as it ends.
    pub steps: Vec<Step>,
    /// Only the output matters. No file comes back, and any other work goes
    /// first: it ends this task, which then has to be started again.
    pub quiet: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub line: String,
    /// The steps after it make no sense when it fails. Otherwise they still run.
    pub needed: bool,
    /// May run at the same time as others next to it that say so too.
    #[serde(default)]
    pub together: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    /// Relative, with forward slashes.
    pub path: String,
    pub size: u64,
    /// BLAKE3 in hex.
    pub hash: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Ok,
    Info { name: String, app_version: String, system: SystemInfo },
    Running,
    /// Numbers of files in the order the client listed them.
    Need(Vec<u32>),
    Output { bytes: u64 },
    /// This step has ended after so many milliseconds, and so many bytes of its
    /// output follow. Of very long output only the beginning comes, and then it
    /// is not `whole`.
    Step { step: u32, code: i32, ms: u64, whole: bool, bytes: u64 },
    /// With `steps`, their exit codes are here too, and `code` is the first one
    /// that is not 0. Steps that did not run are missing at the end.
    Exit { code: i32, steps: Vec<i32> },
    /// So many files have changed. Their list follows, then [`Reply::Need`] goes the
    /// other way, and then their content.
    Files(u32),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_seen_by_an_older_version_is_still_known() {
        let old = r#"{ "name": "PC", "app_version": "0.6.0", "system": { "cpu": "x", "threads": 4, "ram_total": 1, "ram_available": 1, "cpu_load": 4.9 },
            "commands": true, "clipboard": false, "receive": true, "macs": [[1, 2, 3, 4, 5, 6]] }"#;
        let s: Stats = serde_json::from_str(old).unwrap();
        assert_eq!((s.helper, s.silent, s.macs), (true, false, vec![[1, 2, 3, 4, 5, 6]]));
    }
}

//! The window is a web page from this small server. It listens on loopback
//! only, and every request needs a random key that only our window knows, so
//! neither other PCs nor web pages in a browser can use it.
use crate::{
    doctor,
    tasks::Tasks,
    tools::{self, Shortcut},
    update,
    window::Ask,
};
use anyhow::{bail, ensure, Context, Result};
use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::net::TcpListener;
use usync_agent::{firewall, pair::Pairing, power, Hub};
use usync_core::{
    clock,
    job::detached,
    lang,
    protocol::{Mode, OpenKind, Power},
    Fingerprint, Peer,
};
use usync_net::{client::Way, probe};
use usync_sync::session::Deletes;

const HTML: &str = include_str!("../ui/index.html");
const JS: &str = include_str!("../ui/app.js");
const CSS: &str = include_str!("../ui/style.css");
pub struct App {
    pub hub: Arc<Hub>,
    tasks: Arc<Tasks>,
    pairing: Pairing,
    key: String,
    firewall: AtomicBool,
    /// Why other PCs cannot connect here, if it is not the firewall.
    port_error: Mutex<Option<String>>,
    ask: Ask,
}

impl App {
    pub fn new(hub: Arc<Hub>, ask: Ask) -> Result<Arc<Self>> {
        let mut b = [0; 32];
        getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
        Ok(Arc::new(Self {
            tasks: Tasks::new(hub.clone()),
            hub,
            pairing: Default::default(),
            key: b.iter().map(|b| format!("{b:02x}")).collect(),
            firewall: AtomicBool::new(firewall::allowed()),
            port_error: Default::default(),
            ask,
        }))
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// Accepts connections of the other PC. Without a firewall rule nobody
    /// could connect, and Windows would show a confusing question, so then it
    /// listens only on loopback.
    pub async fn listen(self: Arc<Self>) {
        loop {
            let open = firewall::allowed();
            self.firewall.store(open, Ordering::Relaxed);
            let r = async {
                let c = self.hub.home.config()?;
                let ip = if open { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
                let listener = TcpListener::bind((ip, c.port)).await.context("PORT_TAKEN")?;
                *self.port_error.lock().unwrap() = None;
                let fp = self.hub.home.identity()?.fingerprint();
                let _announcement = open.then(|| usync_net::discovery::announce_agent(&c.name, fp, c.port));
                let changed = async {
                    // Reading the rules is quick, but there is no need to hurry
                    // once they are right.
                    let pause = Duration::from_secs(if open { 60 } else { 3 });
                    while firewall::allowed() == open {
                        tokio::time::sleep(pause).await;
                    }
                };
                tokio::select! {
                    r = self.hub.serve(listener) => r,
                    _ = changed => Ok(()),
                }
            };
            if let Err(e) = r.await {
                *self.port_error.lock().unwrap() = Some(format!("{e:#}"));
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    }

    fn state(&self) -> Result<Value> {
        let hub = &self.hub;
        let c = hub.home.config()?;
        let peers: Vec<Value> = hub
            .home
            .peers()?
            .into_iter()
            .map(|p| {
                let online = hub.links.online(p.fingerprint);
                let s = hub.links.stats(p.fingerprint).or_else(|| hub.links.last_seen(p.fingerprint));
                json!({
                    "id": p.fingerprint, "name": s.as_ref().map_or(p.name, |s| s.name.clone()), "addr": p.addr,
                    "online": online, "stats": s, "error": hub.links.error(p.fingerprint),
                })
            })
            .collect();
        let offers: Vec<Value> = hub
            .folders
            .offers()
            .into_iter()
            .map(|(who, o)| json!({ "id": o.folder, "name": o.name, "mode": o.mode, "files": o.files, "bytes": o.bytes, "peer": who }))
            .collect();
        let (step, found) = self.pairing.view();
        let dropped = self.ask.dropped();
        Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "lang": lang::t("en", "sk"),
            "now": clock::now_ms(),
            "me": {
                "name": c.name, "system": hub.links.system(), "firewall": self.firewall.load(Ordering::Relaxed),
                "port_error": *self.port_error.lock().unwrap(), "autostart": Shortcut::Startup.exists(), "send_to": Shortcut::SendTo.exists(),
                "clipboard": c.clipboard, "helper": c.helper, "inbox": c.inbox()?,
            },
            "peers": peers,
            "pairing": { "step": step, "found": found },
            "folders": hub.folders.views(),
            "offers": offers,
            "transfers": hub.inbox.list(),
            "tasks": self.tasks.views(),
            "recent": c.recent,
            "dropped": [dropped.0, dropped.1, dropped.1.iter().any(|p| p.is_dir())],
        }))
    }

    fn peer(&self, id: Fingerprint) -> Result<Peer> {
        self.hub.home.peers()?.into_iter().find(|p| p.fingerprint == id).context("no such PC")
    }

    /// The PC that gets files and commands: one that is on, if there are more.
    fn first(&self) -> Result<Option<Peer>> {
        let mut peers = self.hub.home.peers()?;
        let i = peers.iter().position(|p| self.hub.links.online(p.fingerprint)).unwrap_or(0);
        Ok((!peers.is_empty()).then(|| peers.swap_remove(i)))
    }

    async fn act(self: &Arc<Self>, a: Action) -> Result<Value> {
        let hub = &self.hub;
        let set = |f: &dyn Fn(&mut usync_core::Config)| hub.home.change_config(|c| f(c)).map(|_| Value::Null);
        use Action::*;
        match a {
            State => return self.state(),
            Show => self.ask.show(),
            Quit => self.ask.quit(),
            Restart => self.ask.restart(),
            PairStart => self.pairing.start(hub, self.firewall.load(Ordering::Relaxed)),
            PairStop => self.pairing.stop(),
            PairConnect { addrs } => {
                let port = hub.home.config()?.pair_port;
                let one = |a: &String| {
                    let a = a.trim();
                    a.parse().ok().or_else(|| a.parse::<IpAddr>().ok().map(|ip| SocketAddr::new(ip, port)))
                };
                let addrs: Vec<SocketAddr> = addrs.iter().map(|a| one(a).context("BAD_ADDRESS")).collect::<Result<_>>()?;
                self.pairing.connect(hub, addrs);
            }
            PairDecide { yes } => self.pairing.decide(yes),
            Unpair { peer } => {
                hub.folders.remove_peer(peer);
                hub.home.remove_peer(&peer.to_string())?;
            }
            PickFolder => return Ok(json!(self.ask.folder().await)),
            PickFiles => return Ok(json!(self.ask.files().await)),
            FolderAdd { path, name, peer, mode } => return Ok(json!(hub.folders.add(&path, &name, self.peer(peer)?.fingerprint, mode)?)),
            OfferAccept { id, path } => {
                // Without a choice: Documents would mix with other things.
                let path = match path {
                    Some(p) => p,
                    None => {
                        let offers = hub.folders.offers();
                        let (_, o) = offers.iter().find(|(_, o)| o.folder == id).context("this offer is gone")?;
                        free_folder(&usync_core::paths::profile().context("no profile folder")?.join("UltraSync"), &o.name)
                    }
                };
                hub.folders.accept(&id, &path)?;
            }
            OfferDecline { id } => hub.folders.decline(&id)?,
            FolderRemove { id } => hub.folders.remove(&id)?,
            FolderPause { id, paused } => hub.folders.pause(&id, paused)?,
            FolderSync { id } => hub.folders.sync_now(&id)?,
            FolderSkip { id, skip } => hub.folders.set_skip(&id, skip)?,
            FolderDeletes { id, answer } => hub.folders.answer_deletes(&id, answer)?,
            FolderConflictsSeen { id } => hub.folders.forget_conflicts(&id)?,
            FolderVersions { id } => {
                let me = self.clone();
                let v = tokio::task::spawn_blocking(move || me.hub.folders.versions(&id)).await??;
                return Ok(json!({ "total": v.len(), "list": v.into_iter().take(500).collect::<Vec<_>>() }));
            }
            FolderRestore { id, version } => return Ok(json!(hub.folders.restore(&id, &version)?)),
            Open { path } => open(&path)?,
            Send { paths } => match self.first()? {
                Some(p) => hub.inbox.send(p, paths)?,
                None => bail!("NOT_PAIRED"),
            },
            SendHere { paths } => {
                // From Explorer. Without a paired PC the window explains it.
                if let Some(p) = self.first()? {
                    hub.inbox.send(p, paths)?;
                }
                self.ask.show();
            }
            TransferCancel { id } => hub.inbox.cancel(id),
            TransfersClear => hub.inbox.clear(),
            SetName { name } => {
                let name: String = name.trim().chars().filter(|c| !c.is_control()).take(64).collect();
                ensure!(!name.is_empty(), "the name is empty");
                return set(&|c| c.name = name.clone());
            }
            SetClipboard { on } => return set(&|c| c.clipboard = on),
            SetHelper { on } => {
                set(&|c| c.helper = on)?;
                if on {
                    // A helper that is gone after a restart would be of little use.
                    tokio::task::spawn_blocking(|| Shortcut::Startup.set(true)).await??;
                }
            }
            SetInbox { path } => {
                ensure!(path.is_dir(), "choose a folder");
                return set(&|c| c.inbox = Some(path.clone()));
            }
            SetAutostart { on } => tokio::task::spawn_blocking(move || Shortcut::Startup.set(on)).await??,
            SetSendTo { on } => tokio::task::spawn_blocking(move || Shortcut::SendTo.set(on)).await??,
            Firewall => {
                let ok = tokio::task::spawn_blocking(tools::elevate_firewall).await??;
                ensure!(ok, "FIREWALL_DECLINED");
                self.firewall.store(firewall::allowed(), Ordering::Relaxed);
            }
            PowerAct { peer, action } => {
                hub.links.open(&self.peer(peer)?, OpenKind::Power(action)).await?;
            }
            Wake { peer } => power::wake(&hub.home, &hub.links, peer).await?,
            Retry => hub.links.retry_now(),
            Bench { peer } => {
                let p = self.peer(peer)?;
                return Ok(json!(probe::measure(Way::Links(&hub.links), &p).await?));
            }
            Doctor => return Ok(json!(tokio::task::spawn_blocking(doctor::check).await??)),
            Run { dir, command } => {
                let peer = self.first()?.context("NOT_PAIRED")?;
                return Ok(json!(self.tasks.start(&peer, &dir, &command)?));
            }
            TaskAgain { id } => return Ok(json!(self.tasks.again(&id)?)),
            TaskStop { id } => self.tasks.stop(&id)?,
            TaskForget { id } => self.tasks.forget(&id),
            TaskOutput { id } => return Ok(json!(self.tasks.output(&id))),
            Update => return Ok(json!(tokio::task::spawn_blocking(update::run).await??)),
        }
        Ok(Value::Null)
    }

    /// Number of things that wait for the user. The window opens when it grows.
    pub fn waiting(&self) -> usize {
        self.hub.folders.offers().len()
    }

    /// Whether the PC should not fall asleep now.
    pub fn wants_awake(&self) -> bool {
        self.hub.home.config().is_ok_and(|c| c.helper)
            || self.hub.inbox.list().iter().any(|t| t.state == usync_agent::inbox::State::Running)
            || self.hub.folders.views().iter().any(|f| f.progress.phase != usync_sync::transfer::Phase::Idle)
    }
}

/// `name`, or `name (2)` if there is already something in it.
fn free_folder(base: &Path, name: &str) -> PathBuf {
    let clean: String = name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    let clean = match clean.trim().trim_end_matches('.') {
        "" => "folder",
        c => c,
    };
    let empty = |p: &PathBuf| std::fs::read_dir(p).map_or(!p.exists(), |mut d| d.next().is_none());
    (1..).map(|n| base.join(if n == 1 { clean.to_string() } else { format!("{clean} ({n})") })).find(empty).expect("endless")
}

/// Shows a file or folder in Explorer. Never runs it.
fn open(path: &Path) -> Result<()> {
    ensure!(path.is_absolute() && path.exists(), "GONE: {} no longer exists", path.display());
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let mut c = detached(format!("{system}\\explorer.exe"));
    if path.is_dir() {
        c.arg(path);
    } else {
        use std::os::windows::process::CommandExt;
        // Windows file names cannot contain quotes.
        c.raw_arg(format!("/select,\"{}\"", path.display()));
    }
    c.spawn()?;
    Ok(())
}

pub fn browser(url: &str) -> Result<()> {
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    detached(format!("{system}\\System32\\rundll32.exe")).args(["url.dll,FileProtocolHandler", url]).spawn()?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
enum Action {
    State,
    Show,
    Quit,
    Restart,
    PairStart,
    PairStop,
    PairConnect { addrs: Vec<String> },
    PairDecide { yes: bool },
    Unpair { peer: Fingerprint },
    PickFolder,
    PickFiles,
    FolderAdd { path: PathBuf, #[serde(default)] name: String, peer: Fingerprint, mode: Mode },
    OfferAccept { id: String, path: Option<PathBuf> },
    OfferDecline { id: String },
    FolderRemove { id: String },
    FolderPause { id: String, paused: bool },
    FolderSync { id: String },
    FolderSkip { id: String, skip: Vec<String> },
    FolderDeletes { id: String, answer: Deletes },
    FolderConflictsSeen { id: String },
    FolderVersions { id: String },
    FolderRestore { id: String, version: String },
    Open { path: PathBuf },
    Send { paths: Vec<PathBuf> },
    SendHere { paths: Vec<PathBuf> },
    TransferCancel { id: u64 },
    TransfersClear,
    SetName { name: String },
    SetClipboard { on: bool },
    SetHelper { on: bool },
    SetInbox { path: PathBuf },
    SetAutostart { on: bool },
    SetSendTo { on: bool },
    Firewall,
    PowerAct { peer: Fingerprint, action: Power },
    Wake { peer: Fingerprint },
    Retry,
    Bench { peer: Fingerprint },
    Doctor,
    Run { dir: PathBuf, command: String },
    TaskAgain { id: String },
    TaskStop { id: String },
    TaskForget { id: String },
    TaskOutput { id: String },
    Update,
}

fn page(kind: &'static str, name: &str, body: &'static str) -> Response {
    // While developing, changes show without building again.
    let fresh = cfg!(debug_assertions).then(|| std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("ui").join(name)).ok()).flatten();
    const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
    let h = [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    (h, fresh.map_or(std::borrow::Cow::Borrowed(body), Into::into)).into_response()
}

/// Same length of time for every wrong key.
fn equal(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

async fn api(State(me): State<(Arc<App>, u16)>, headers: HeaderMap, body: Bytes) -> Response {
    let (app, port) = me;
    let text = |h: &str| headers.get(h).and_then(|v| v.to_str().ok()).unwrap_or_default();
    // The host check stops pages that point their own name at 127.0.0.1.
    if text("host") != format!("127.0.0.1:{port}") || !equal(text("x-ultrasync"), &app.key) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let action: Action = match serde_json::from_slice(&body) {
        Ok(a) => a,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": e.to_string() }))).into_response(),
    };
    match app.act(action).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "error": format!("{e:#}") }))).into_response(),
    }
}

pub async fn serve(app: Arc<App>, listener: TcpListener) -> Result<()> {
    let port = listener.local_addr()?.port();
    let router = Router::new()
        .route("/", get(|| async { page("text/html; charset=utf-8", "index.html", HTML) }))
        .route("/app.js", get(|| async { page("text/javascript; charset=utf-8", "app.js", JS) }))
        .route("/style.css", get(|| async { page("text/css; charset=utf-8", "style.css", CSS) }))
        .route("/api", post(api))
        .with_state((app, port));
    Ok(axum::serve(listener, router).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_from_the_other_pc_are_made_safe() {
        let d = tempfile::tempdir().unwrap();
        let name = |n: &str| free_folder(d.path(), n).file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name("a/b:c"), "a_b_c");
        assert_eq!(name(".."), "folder");
        std::fs::create_dir(d.path().join("Docs")).unwrap();
        assert_eq!(name("Docs"), "Docs", "an empty folder can be used");
        std::fs::write(d.path().join("Docs/x"), "").unwrap();
        assert_eq!(name("Docs"), "Docs (2)");
    }
}

//! The window is a web page from this small server. It listens on loopback
//! only, and every request needs a random key that only our window knows, so
//! neither other PCs nor web pages in a browser can use it.
use crate::{
    ahead::{Ahead, Said, Want},
    care::Care,
    checks,
    claude_code::{self, Connect}, doctor,
    review::{Choice, Review},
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
use serde::{Deserialize, Serialize};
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
use usync_agent::{firewall, inbox::free_folder, pair::Pairing, power, Hub};
use usync_core::{
    clock, game,
    job::detached,
    lang,
    protocol::{Mode, OpenKind, Power},
    sysinfo, Fingerprint, Peer,
};
use usync_jobs::{sessions, shift::Request, snapshot, tools as programs};
use usync_net::{client::Way, probe};
use usync_service::{install, Place};
use usync_sync::session::Deletes;

const HTML: &str = include_str!("../ui/index.html");
const JS: &str = include_str!("../ui/app.js");
const CSS: &str = include_str!("../ui/style.css");
/// On a silent PC the services do all the work, and the window shows only this.
#[derive(Clone, Debug, Serialize)]
struct Silent {
    on: bool,
    /// It is just being changed.
    busy: bool,
    error: Option<String>,
}

pub struct App {
    pub hub: Arc<Hub>,
    care: Arc<Care>,
    tasks: Arc<Tasks>,
    ahead: Arc<Ahead>,
    review: Arc<Review>,
    silent: Option<Mutex<Silent>>,
    pairing: Pairing,
    key: String,
    firewall: AtomicBool,
    /// Why other PCs cannot connect here, if it is not the firewall.
    port_error: Mutex<Option<String>>,
    ask: Ask,
}

impl App {
    /// `silent` is `None` on a usual PC. Otherwise it tells whether the services
    /// are installed.
    pub fn new(hub: Arc<Hub>, ask: Ask, silent: Option<bool>) -> Result<Arc<Self>> {
        let mut b = [0; 32];
        getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
        let care = Care::new(hub.clone(), programs::mine);
        let ahead = Ahead::new(hub.clone(), care.clone(), sysinfo::on_battery);
        let tasks = Tasks::new(hub.clone(), care.clone(), ahead.clone());
        Ok(Arc::new(Self {
            review: Review::new(hub.clone(), tasks.clone()),
            tasks,
            ahead,
            care,
            silent: silent.map(|on| Mutex::new(Silent { on, busy: false, error: None })),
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

    /// Begins to work, or to turn this PC into a silent one or back.
    pub fn start(self: &Arc<Self>, silent: Option<bool>) -> Result<()> {
        if self.silent.is_some() {
            if let Some(on) = silent {
                tokio::spawn(self.clone().change(on));
            }
            return Ok(());
        }
        self.hub.start()?;
        let home = self.hub.home.clone();
        game::watch(move || home.config().is_ok_and(|c| c.games));
        self.tasks.resume();
        tokio::spawn(self.care.clone().run());
        tokio::spawn(self.ahead.clone().run());
        tokio::spawn(self.review.clone().run());
        let home = self.hub.home.clone();
        tokio::task::spawn_blocking(move || claude_code::refresh(&home));
        tokio::spawn(self.clone().listen());
        Ok(())
    }

    async fn change(self: Arc<Self>, on: bool) {
        let Some(silent) = &self.silent else { return };
        *silent.lock().unwrap() = Silent { on: !on, busy: true, error: None };
        let home = self.hub.home.clone();
        let r = tokio::task::spawn_blocking(move || tools::silent(&home, on)).await.map_err(Into::into).and_then(|r| r);
        if r.is_ok() && !on {
            return self.ask.restart(None);
        }
        let error = r.err().map(|e| format!("{e:#}"));
        *silent.lock().unwrap() = Silent { on: install::installed(&Place::default()), busy: false, error };
    }

    /// Accepts connections of the other PC. Without a firewall rule nobody
    /// could connect, and Windows would show a confusing question, so then it
    /// listens only on loopback.
    async fn listen(self: Arc<Self>) {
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
        if let Some(silent) = &self.silent {
            return Ok(json!({
                "version": env!("CARGO_PKG_VERSION"), "lang": lang::t("en", "sk"), "now": clock::now_ms(),
                "me": { "name": c.name }, "silent": *silent.lock().unwrap(), "files": Place::default().files()?,
            }));
        }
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
                    "place": hub.links.place(p.fingerprint), "step": self.care.step(p.fingerprint),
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
                "clipboard": c.clipboard, "games": c.games, "playing": game::playing(), "taken": game::taken(), "saving": c.games && sysinfo::saving(), "helper": c.helper, "inbox": c.inbox()?,
                "secrets_from": c.secrets_from, "wake": c.wake, "claude": claude_code::connected(&self.hub.home),
            },
            "peers": peers,
            "pairing": { "step": step, "found": found },
            "folders": hub.folders.views(),
            "offers": offers,
            "transfers": hub.inbox.list(),
            "tasks": self.tasks.views(),
            "checks": self.ahead.views(),
            "review": self.review.views(),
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
        let allowed = matches!(a, State | Show | Quit | Restart | Open { .. } | SetSilent { .. });
        ensure!(self.silent.is_none() || allowed, "SILENT_HERE: this PC only works for others");
        match a {
            State => return self.state(),
            Show => self.ask.show(),
            Quit => self.ask.quit(),
            Restart => self.ask.restart(None),
            SetSilent { on } => {
                ensure!(!on || !hub.home.peers()?.is_empty(), "NOT_PAIRED");
                match self.silent {
                    // The port and the connections have to be free for the services.
                    None => self.ask.restart(Some(on)),
                    Some(_) => drop(tokio::spawn(self.clone().change(on))),
                }
            }
            SetWake { on } => return set(&|c| c.wake = on),
            SetClaude { on, guard } => {
                let to = if !on { Connect::Off } else if guard { Connect::Guard } else { Connect::On };
                let home = hub.home.clone();
                tokio::task::spawn_blocking(move || claude_code::connect(&home, to)).await??;
            }
            Login { peer, token } => self.care.login(&self.peer(peer)?, &token).await?,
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
            SetGames { on } => {
                let r = set(&|c| c.games = on);
                // Claude Code hears about games only as long as someone wants this.
                let home = hub.home.clone();
                tokio::task::spawn_blocking(move || claude_code::refresh(&home)).await?;
                return r;
            }
            Playing { took } => {
                took.into_iter().for_each(game::took);
                return Ok(json!(game::playing()));
            }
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
            TaskAgain { id } => {
                let peer = self.first()?.context("NOT_PAIRED")?;
                let tasks = self.tasks.clone();
                return Ok(json!(tokio::task::spawn_blocking(move || tasks.again(&id, &peer)).await??));
            }
            TaskStop { id } => self.tasks.stop(&id)?,
            TaskForget { id } => self.tasks.forget(&id),
            TaskOutput { id } => return Ok(json!(self.tasks.output(&id))),
            TaskFinish { id } => self.tasks.finish(&id).await?,
            Sessions => return Ok(json!(tokio::task::spawn_blocking(|| sessions::recent(12)).await?)),
            Handoff { dir, session, title, prompt, model, until } => {
                let peer = self.first()?.context("NOT_PAIRED")?;
                let tasks = self.tasks.clone();
                let work = move || {
                    let session = session.map(|id| sessions::by_id(&id).context("SESSION_GONE")).transpose()?;
                    let first = |s: &str| s.lines().map(str::trim).find(|l| !l.is_empty()).map(String::from);
                    let title = first(&title).or_else(|| first(&prompt)).or_else(|| session.as_ref().map(|s| s.title.clone())).context("NO_COMMAND")?;
                    let request = Request {
                        dir: session.as_ref().map(|s| s.dir.clone()).or(dir).context("NO_COMMAND")?,
                        session: session.map(|s| s.file),
                        title: title.chars().take(90).collect(),
                        prompt,
                        model,
                        until,
                        // Decided for the project in the settings, not by who asks.
                        secrets: false,
                    };
                    tasks.start_shift(&peer, request)
                };
                return Ok(json!(tokio::task::spawn_blocking(work).await??));
            }
            Secrets { dir, allow } => {
                let dir = if allow { snapshot::root(&dir).unwrap_or(dir) } else { dir };
                let changed = dir.clone();
                self.hub.home.change_config(|c| {
                    c.secrets_from.retain(|p| *p != dir);
                    if allow {
                        c.secrets_from.push(dir);
                    }
                })?;
                self.review.again(&changed);
            }
            ShiftChanges { id } => {
                let tasks = self.tasks.clone();
                let mut text = tokio::task::spawn_blocking(move || tasks.changes(&id)).await??;
                // More than this nobody reads in a window.
                if let Some((end, _)) = text.char_indices().nth(400_000) {
                    text.truncate(end);
                    text += "\n…";
                }
                return Ok(json!(text));
            }
            ShiftAdopt { id } => {
                let tasks = self.tasks.clone();
                tokio::task::spawn_blocking(move || tasks.adopt(&id)).await??;
            }
            ShiftDiscard { id } => {
                let tasks = self.tasks.clone();
                tokio::task::spawn_blocking(move || tasks.discard(&id)).await??;
            }
            ShiftContinue { id } => {
                let (dir, session, say) = self.tasks.go_on(&id)?;
                tools::continue_session(&dir, &session, &say)?;
            }
            Check { dir, line } => return Ok(json!(self.ahead.ask(&dir, &line).await?)),
            CheckWait { dir, line, key } => return Ok(json!(self.ahead.answer(&dir, &line, &key).await?)),
            CheckDone { dir, line, key, here, waited, ready, rough } => self.ahead.done(dir, line, key, here, waited, ready, rough),
            CheckPlan { dir } => {
                let lines = self.review.chosen(&dir).unwrap_or_else(|| checks::offered(&dir).into_iter().filter(|l| checks::kind_of_line(&dir, l).is_some()).collect());
                return Ok(json!(self.ahead.plan(&dir, lines).await?));
            }
            CheckNow { dir, key, wants } => self.ahead.now(&dir, &key, wants)?,
            CheckNews { dir } => return Ok(json!(self.ahead.news(&dir).await?)),
            CheckLeave { dir } => return Ok(json!(self.ahead.leave(&dir))),
            ChecksForget => self.ahead.forget(),
            ReviewAdd { dir } => self.review.add(&dir)?,
            ReviewSet { dir, auto, backup, steps } => self.review.set(&dir, auto, backup, steps)?,
            ReviewRemove { dir } => self.review.remove(&dir)?,
            ReviewCheck { dir } => self.review.check(&dir).await?,
            ReviewOutput { dir, step } => return Ok(json!(self.review.output(&dir, step)?)),
            ReviewFix { dir } => {
                let review = self.review.clone();
                return Ok(json!(tokio::task::spawn_blocking(move || review.fix(&dir)).await??));
            }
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
        if self.silent.is_some() {
            return false;
        }
        self.hub.home.config().is_ok_and(|c| c.helper)
            || self.tasks.handing_over()
            || self.hub.inbox.list().iter().any(|t| t.state == usync_agent::inbox::State::Running)
            || self.hub.folders.views().iter().any(|f| f.progress.phase != usync_sync::transfer::Phase::Idle)
    }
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
    /// Whether this PC gives way to games, and whether it does now.
    SetGames { on: bool },
    /// `took` is how long the other PC has just worked for this one, in milliseconds.
    Playing { #[serde(default)] took: Option<u64> },
    SetHelper { on: bool },
    /// Turns this PC into a silent one, or back.
    SetSilent { on: bool },
    /// Whether silent PCs wake up together with this one.
    SetWake { on: bool },
    /// Whether Claude Code here uses the other PC, see `claude_code`.
    SetClaude { on: bool, #[serde(default)] guard: bool },
    /// The login for Claude Code on the other PC. Without a token it is taken away.
    Login { peer: Fingerprint, token: String },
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
    TaskFinish { id: String },
    Sessions,
    /// Work for Claude Code on the other PC: a session, or a folder and a prompt.
    Handoff {
        dir: Option<PathBuf>,
        session: Option<String>,
        #[serde(default)]
        title: String,
        #[serde(default)]
        prompt: String,
        model: Option<String>,
        until: Option<u64>,
    },
    /// Files that look like passwords may, or may no longer, leave this project.
    Secrets { dir: PathBuf, allow: bool },
    ShiftChanges { id: String },
    ShiftAdopt { id: String },
    ShiftDiscard { id: String },
    ShiftContinue { id: String },
    /// From the stand-in for npm: where should this check run, what did the other
    /// PC say, and how did it end.
    Check { dir: PathBuf, line: String },
    CheckWait { dir: PathBuf, line: String, key: String },
    CheckDone { dir: PathBuf, line: String, key: String, here: Option<Said>, waited: u64, ready: bool, #[serde(default)] rough: bool },
    /// From `usync check`: what belongs to it, and what the other PC should do of it.
    CheckPlan { dir: PathBuf },
    CheckNow { dir: PathBuf, key: String, wants: Vec<Want> },
    /// From `usync run`, when the other PC is busy with this project.
    CheckLeave { dir: PathBuf },
    /// From Claude Code, when it wants to stop working in this folder.
    CheckNews { dir: PathBuf },
    ChecksForget,
    /// Projects that the other PC looks after, see `review`.
    ReviewAdd { dir: PathBuf },
    ReviewSet { dir: PathBuf, auto: bool, backup: bool, steps: Vec<Choice> },
    ReviewRemove { dir: PathBuf },
    ReviewCheck { dir: PathBuf },
    ReviewOutput { dir: PathBuf, step: usize },
    ReviewFix { dir: PathBuf },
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

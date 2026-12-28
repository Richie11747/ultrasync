//! One lasting connection to each paired PC while both programs run.
//!
//! It shows who is online, carries short [`Note`]s, and gives a way to reach a
//! PC whose firewall lets nobody in: that PC is asked to connect to us, and the
//! roles on the new connection are then swapped.
use crate::{
    client, frame,
    nearby::{self, Place},
    Stream,
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{broadcast, mpsc, oneshot, Notify},
    time::{interval, sleep, timeout},
};
use usync_core::{
    config::{read_json, write_json},
    paths,
    protocol::{Note, Open, OpenKind, Reply, Stats, HEARTBEAT, HEARTBEAT_LIMIT, PROTOCOL_VERSION},
    sysinfo::{macs, Monitor, SystemInfo},
    Fingerprint, Home, Peer,
};

const SEEN: &str = "seen.json";
const RETRY_FIRST: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// How often the whole network is searched for a PC that does not answer.
const SEARCH: Duration = Duration::from_secs(600);
const REVERSE_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Debug)]
pub enum Event {
    Up(Fingerprint),
    Down(Fingerprint),
    /// Everything except `Stats` and `Reverse`, which are handled here.
    Note(Fingerprint, Note),
}

struct Live {
    id: u64,
    notes: mpsc::Sender<Note>,
    /// The other PC started this connection, so we do not know whether we could.
    accepted: bool,
    stats: Option<Stats>,
}

type Handler = Box<dyn Fn(Stream, Fingerprint) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub struct Links {
    home: Home,
    /// Usually one link per PC. Two if both connected at the same moment, which is harmless.
    live: Mutex<HashMap<Fingerprint, Vec<Live>>>,
    waiting: Mutex<HashMap<u64, (Fingerprint, oneshot::Sender<Stream>)>>,
    errors: Mutex<HashMap<Fingerprint, String>>,
    places: Mutex<HashMap<Fingerprint, Place>>,
    events: broadcast::Sender<Event>,
    handler: OnceLock<Handler>,
    ids: AtomicU64,
    retry: Notify,
    system: Mutex<Option<SystemInfo>>,
    seen: Mutex<HashMap<String, Stats>>,
    tools: OnceLock<Box<dyn Fn() -> Vec<String> + Send + Sync>>,
}

impl Links {
    pub fn new(home: Home) -> Arc<Self> {
        let seen = read_json(&home.path().join(SEEN)).inspect_err(|e| eprintln!("{e:#}")).ok().flatten().unwrap_or_default();
        Arc::new(Self {
            home,
            live: Default::default(),
            waiting: Default::default(),
            errors: Default::default(),
            places: Default::default(),
            events: broadcast::channel(256).0,
            handler: OnceLock::new(),
            ids: AtomicU64::new(1),
            retry: Notify::new(),
            system: Default::default(),
            seen: Mutex::new(seen),
            tools: OnceLock::new(),
        })
    }

    /// Sets what serves a connection on which the other PC became the client.
    pub fn on_stream(&self, h: Handler) {
        let _ = self.handler.set(h);
    }

    /// Sets what tells other PCs which programs are here.
    pub fn on_tools(&self, f: impl Fn() -> Vec<String> + Send + Sync + 'static) {
        let _ = self.tools.set(Box::new(f));
    }

    pub fn home(&self) -> &Home {
        &self.home
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Latest numbers from a connected PC, `None` if it is offline.
    pub fn stats(&self, who: Fingerprint) -> Option<Stats> {
        self.live.lock().unwrap().get(&who)?.iter().find_map(|l| l.stats.clone())
    }

    /// The last numbers from a PC that may be offline now.
    pub fn last_seen(&self, who: Fingerprint) -> Option<Stats> {
        self.seen.lock().unwrap().get(&who.to_string()).cloned()
    }

    fn remember(&self, who: Fingerprint, s: &Stats) {
        let mut seen = self.seen.lock().unwrap();
        let old = seen.insert(who.to_string(), s.clone());
        // The rest changes all the time and is not worth writing.
        if old.is_none_or(|o| (&o.name, &o.app_version, &o.macs, o.silent) != (&s.name, &s.app_version, &s.macs, s.silent)) {
            let _ = write_json(&self.home.path().join(SEEN), &*seen);
        }
    }

    pub fn online(&self, who: Fingerprint) -> bool {
        self.live.lock().unwrap().contains_key(&who)
    }

    /// Why the last attempt to reach this PC failed.
    pub fn error(&self, who: Fingerprint) -> Option<String> {
        self.errors.lock().unwrap().get(&who).cloned()
    }

    /// Whether the network card of a PC that does not answer is in this network.
    /// `None` if that is not known.
    pub fn place(&self, who: Fingerprint) -> Option<Place> {
        self.places.lock().unwrap().get(&who).copied()
    }

    /// Looks for the network card of a PC that does not answer: where it was found
    /// last, and with `everywhere` in the whole network.
    pub async fn look(&self, peer: &Peer, everywhere: bool) -> Option<Place> {
        let macs = self.last_seen(peer.fingerprint)?.macs;
        let addr = moved(&peer.addr, self.place(peer.fingerprint)).unwrap_or_else(|| peer.addr.clone());
        tokio::task::spawn_blocking(move || nearby::find(&macs, &addr, everywhere)).await.ok()?
    }

    /// Latest numbers of this PC.
    pub fn system(&self) -> Option<SystemInfo> {
        self.system.lock().unwrap().clone()
    }

    /// Tries to reach offline PCs now instead of at the next planned time.
    pub fn retry_now(&self) {
        self.retry.notify_waiters();
    }

    /// Sends a note. False if the PC is offline.
    pub fn note(&self, who: Fingerprint, note: Note) -> bool {
        self.live.lock().unwrap().get(&who).is_some_and(|v| v.last().is_some_and(|l| l.notes.try_send(note).is_ok()))
    }

    /// Like [`client::open`], but also works when only the other PC can connect.
    pub async fn open(&self, peer: &Peer, kind: OpenKind) -> Result<(Stream, Reply)> {
        // If the only link was started by the other PC, we may be unable to reach it.
        let only_back = self.live.lock().unwrap().get(&peer.fingerprint).is_some_and(|v| v.iter().all(|l| l.accepted));
        if !only_back {
            return client::open(&self.home, peer, kind).await;
        }
        let token = random()?;
        let (tx, rx) = oneshot::channel();
        self.waiting.lock().unwrap().insert(token, (peer.fingerprint, tx));
        self.note(peer.fingerprint, Note::Reverse { token });
        let stream = timeout(REVERSE_TIMEOUT, rx).await;
        self.waiting.lock().unwrap().remove(&token);
        let stream = stream.context("the other PC did not connect back")??;
        client::start(stream, &peer.name, kind).await
    }

    /// Server side of `OpenKind::Reverse`.
    pub async fn accept_reverse(&self, mut s: Stream, from: Fingerprint, token: u64) -> Result<()> {
        let waiting = {
            let mut w = self.waiting.lock().unwrap();
            if w.get(&token).is_some_and(|(who, _)| *who == from) { w.remove(&token) } else { None }
        };
        let (_, tx) = waiting.context("nobody waits for this connection")?;
        frame::write(&mut s, &Reply::Ok).await?;
        let _ = tx.send(s);
        Ok(())
    }

    /// Server side of `OpenKind::Link`.
    pub async fn accept_link(self: &Arc<Self>, mut s: Stream, from: Fingerprint) -> Result<()> {
        frame::write(&mut s, &Reply::Ok).await?;
        // The address may have changed since pairing.
        if let Ok(ip) = s.get_ref().0.peer_addr().map(|a| a.ip()) {
            let known = self.home.peers()?.into_iter().find(|p| p.fingerprint == from);
            if let Some(Ok(mut addr)) = known.map(|p| p.addr.parse::<std::net::SocketAddr>()) {
                addr.set_ip(ip);
                self.home.move_peer(from, &addr.to_string())?;
            }
        }
        self.live_until_gone(s, from, true).await
    }

    /// Measures this PC and keeps links to all paired PCs. Never returns.
    pub async fn run(self: Arc<Self>) {
        let me = self.clone();
        std::thread::spawn(move || {
            let mut m = Monitor::default();
            loop {
                std::thread::sleep(Duration::from_millis(1500));
                *me.system.lock().unwrap() = Some(m.sample());
            }
        });
        let running: Arc<Mutex<HashSet<Fingerprint>>> = Default::default();
        let mut tick = interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            for p in self.home.peers().unwrap_or_default() {
                if running.lock().unwrap().insert(p.fingerprint) {
                    let (me, running) = (self.clone(), running.clone());
                    tokio::spawn(async move {
                        me.keep(p.fingerprint).await;
                        running.lock().unwrap().remove(&p.fingerprint);
                        me.errors.lock().unwrap().remove(&p.fingerprint);
                        me.places.lock().unwrap().remove(&p.fingerprint);
                    });
                }
            }
        }
    }

    /// Reconnects to one PC until it is unpaired.
    async fn keep(self: &Arc<Self>, who: Fingerprint) {
        let mut wait = RETRY_FIRST;
        let mut searched: Option<Instant> = None;
        loop {
            let Some(peer) = self.home.peers().unwrap_or_default().into_iter().find(|p| p.fingerprint == who) else { return };
            if !self.online(who) {
                let mut link = client::open(&self.home, &peer, OpenKind::Link).await;
                if link.is_err() {
                    let everywhere = searched.is_none_or(|s| s.elapsed() > SEARCH);
                    let place = self.look(&peer, everywhere).await;
                    if everywhere {
                        searched = Some(Instant::now());
                    }
                    let addr = moved(&peer.addr, place);
                    if let Some(addr) = &addr {
                        // Some routers and firewalls stop mDNS, so this may be the only way to it.
                        let there = Peer { addr: addr.clone(), ..peer.clone() };
                        if let Ok(l) = client::open(&self.home, &there, OpenKind::Link).await {
                            let _ = self.home.move_peer(who, addr);
                            link = Ok(l);
                        }
                    }
                    let mut places = self.places.lock().unwrap();
                    match place {
                        // Only the search of the whole network can tell that it is not there.
                        Some(Place::Gone) if !everywhere && matches!(places.get(&who), Some(Place::Here(_))) => searched = None,
                        Some(p) if link.is_err() && !self.online(who) => _ = places.insert(who, p),
                        _ => _ = places.remove(&who),
                    }
                }
                match link {
                    Ok((s, _)) => {
                        wait = RETRY_FIRST;
                        searched = None;
                        self.errors.lock().unwrap().remove(&who);
                        let _ = self.live_until_gone(s, who, false).await;
                    }
                    Err(e) => {
                        self.errors.lock().unwrap().insert(who, format!("{e:#}"));
                        wait = (wait * 2).min(RETRY_MAX);
                    }
                }
            }
            tokio::select! {
                _ = sleep(wait) => {}
                _ = self.retry.notified() => searched = None,
            }
        }
    }

    fn my_stats(&self) -> Option<Note> {
        let system = self.system()?;
        let c = self.home.config().ok()?;
        Some(Note::Stats(Box::new(Stats {
            name: c.name,
            app_version: env!("CARGO_PKG_VERSION").into(),
            system,
            helper: c.helper,
            clipboard: c.clipboard,
            macs: macs(),
            silent: c.worker.is_some(),
            claude: self.home.token_file().exists() || claude_login(),
            tools: self.tools.get().map(|t| t()).unwrap_or_default(),
        })))
    }

    async fn live_until_gone(self: &Arc<Self>, s: Stream, who: Fingerprint, accepted: bool) -> Result<()> {
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::channel(64);
        let first = {
            let mut live = self.live.lock().unwrap();
            let links = live.entry(who).or_default();
            links.push(Live { id, notes: tx, accepted, stats: None });
            links.len() == 1
        };
        self.errors.lock().unwrap().remove(&who);
        self.places.lock().unwrap().remove(&who);
        if first {
            let _ = self.events.send(Event::Up(who));
        }
        let (mut r, mut w) = tokio::io::split(s);
        let send = async {
            let mut tick = interval(HEARTBEAT);
            loop {
                let note = tokio::select! {
                    n = rx.recv() => n.context("the link was dropped")?,
                    _ = tick.tick() => match self.my_stats() {
                        Some(n) => n,
                        // Not measured yet, try again soon.
                        None => { tick.reset_after(Duration::from_millis(300)); continue }
                    },
                };
                timeout(HEARTBEAT_LIMIT, frame::write(&mut w, &note)).await.context("the other PC went silent")??;
            }
        };
        let receive = async {
            loop {
                let note: Note = timeout(HEARTBEAT_LIMIT, frame::read(&mut r)).await.context("the other PC went silent")??;
                // Unpairing must take effect on connections that are open too.
                ensure!(self.home.peers()?.iter().any(|p| p.fingerprint == who), "no longer paired");
                match note {
                    Note::Stats(s) => {
                        self.remember(who, &s);
                        let mut live = self.live.lock().unwrap();
                        if let Some(l) = live.get_mut(&who).and_then(|v| v.iter_mut().find(|l| l.id == id)) {
                            l.stats = Some(*s);
                        }
                    }
                    Note::Reverse { token } => {
                        let me = self.clone();
                        tokio::spawn(async move {
                            if let Err(e) = me.connect_back(who, token).await {
                                eprintln!("connecting back failed: {e:#}");
                            }
                        });
                    }
                    n => {
                        let _ = self.events.send(Event::Note(who, n));
                    }
                }
            }
        };
        let result: Result<()> = tokio::select! { r = send => r, r = receive => r };
        let mut live = self.live.lock().unwrap();
        let links = live.entry(who).or_default();
        links.retain(|l| l.id != id);
        if links.is_empty() {
            live.remove(&who);
            let _ = self.events.send(Event::Down(who));
        }
        result
    }

    async fn connect_back(&self, who: Fingerprint, token: u64) -> Result<()> {
        let peer = self.home.peers()?.into_iter().find(|p| p.fingerprint == who).context("no longer paired")?;
        let (s, _) = client::open(&self.home, &peer, OpenKind::Reverse { token }).await?;
        let handler = self.handler.get().context("nothing serves connections here")?;
        handler(s, who).await;
        Ok(())
    }
}

/// Where to try a PC whose network card has another address now.
fn moved(addr: &str, place: Option<Place>) -> Option<String> {
    let Some(Place::Here(ip)) = place else { return None };
    let mut to: std::net::SocketAddr = addr.parse().ok()?;
    if to.ip() == ip {
        return None;
    }
    to.set_ip(ip.into());
    Some(to.to_string())
}

/// Whether the user of this PC is logged in to Claude Code.
fn claude_login() -> bool {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| Some(paths::profile()?.join(".claude")));
    dir.is_some_and(|d| d.join(".credentials.json").exists())
}

/// Reads the first frame of a connection and checks the version.
pub fn check(open: Open) -> Result<OpenKind> {
    ensure!(
        open.version == PROTOCOL_VERSION || matches!(open.kind, OpenKind::Update { .. }),
        "protocol {} here, {} there; update UltraSync on both PCs",
        PROTOCOL_VERSION,
        open.version
    );
    Ok(open.kind)
}

fn random() -> Result<u64> {
    let mut b = [0; 8];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(u64::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tries_a_new_address_only_after_a_move() {
        let here = |ip: &str| Some(Place::Here(ip.parse().unwrap()));
        assert_eq!(moved("192.168.0.160:47800", here("192.168.0.77")).as_deref(), Some("192.168.0.77:47800"));
        assert_eq!(moved("192.168.0.160:47800", here("192.168.0.160")), None);
        assert_eq!(moved("192.168.0.160:47800", Some(Place::Gone)), None);
        assert_eq!(moved("192.168.0.160:47800", None), None);
    }
}

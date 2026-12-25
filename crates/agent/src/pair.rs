//! Pairing from a window: both PCs wait and search at the same time, and the
//! user starts on either of them.
use crate::Hub;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle, time::timeout};
use usync_core::Home;
use usync_net::{client, discovery, pairing};

#[derive(Clone, Debug, Default, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Step {
    #[default]
    Off,
    /// Waiting and searching.
    Search,
    Connecting,
    /// The user compares the codes.
    Code { code: String },
    /// Confirmed here, not yet on the other PC.
    Confirmed { code: String },
    Done { name: String },
    Failed { error: String },
}

#[derive(Clone, Debug, Serialize)]
pub struct Device {
    pub name: String,
    pub addrs: Vec<SocketAddr>,
}

#[derive(Default)]
struct Inner {
    step: Step,
    found: Vec<Device>,
    decision: Option<oneshot::Sender<bool>>,
    tasks: Vec<JoinHandle<()>>,
}

#[derive(Clone, Default)]
pub struct Pairing(Arc<Mutex<Inner>>);

impl Pairing {
    pub fn view(&self) -> (Step, Vec<Device>) {
        let i = self.0.lock().unwrap();
        (i.step.clone(), i.found.clone())
    }

    pub fn stop(&self) {
        let mut i = self.0.lock().unwrap();
        i.tasks.drain(..).for_each(|t| t.abort());
        *i = Inner::default();
    }

    /// Waits for the other PC and searches for it. `open` tells whether the
    /// firewall lets others in; without it only we can start.
    pub fn start(&self, hub: &Arc<Hub>, open: bool) {
        self.stop();
        self.0.lock().unwrap().step = Step::Search;
        let (me, home) = (self.clone(), hub.home.clone());
        let wait = tokio::spawn(async move {
            let r = me.wait(&home, open).await;
            me.end(r);
        });
        let (me, home) = (self.clone(), hub.home.clone());
        let search = tokio::spawn(async move {
            while matches!(me.view().0, Step::Search) {
                if let Ok(found) = me.search(&home).await {
                    me.0.lock().unwrap().found = found;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        self.0.lock().unwrap().tasks.extend([wait, search]);
    }

    async fn search(&self, home: &Home) -> Result<Vec<Device>> {
        let me = home.identity()?.fingerprint().to_string();
        let found = discovery::find_pairing(Duration::from_secs(4)).await?;
        let other = found.into_iter().filter(|f| f.fingerprint != me && !f.addrs.is_empty());
        let clean = |n: String| n.chars().filter(|c| !c.is_control()).take(64).collect();
        Ok(other.map(|f| Device { name: clean(f.name), addrs: f.addrs }).take(20).collect())
    }

    async fn wait(&self, home: &Home, open: bool) -> Result<String> {
        let c = home.config()?;
        let ip = if open { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
        let listener = TcpListener::bind((ip, c.pair_port)).await.context("PAIR_PORT: another pairing is running on this PC")?;
        let _announcement = open.then(|| discovery::announce_pairing(&c.name, home.identity()?.fingerprint(), c.pair_port));
        let me = self.clone();
        Ok(pairing::respond(home, listener, |code| me.ask(code)).await?.name)
    }

    /// Starts pairing with one of the found PCs, or with a typed address.
    pub fn connect(&self, hub: &Arc<Hub>, addrs: Vec<SocketAddr>) {
        let mut i = self.0.lock().unwrap();
        // The other side cannot start at the same time as we do.
        i.tasks.drain(..).for_each(|t| t.abort());
        i.step = Step::Connecting;
        let (me, home) = (self.clone(), hub.home.clone());
        i.tasks.push(tokio::spawn(async move {
            let r = me.initiate(&home, addrs).await;
            me.end(r);
        }));
    }

    async fn initiate(&self, home: &Home, addrs: Vec<SocketAddr>) -> Result<String> {
        let mut last = None;
        for a in addrs {
            // A PC can have several addresses; use the first that answers.
            // Closed at once: the other side serves one connection at a time.
            let answer = timeout(client::CONNECT_TIMEOUT, tokio::net::TcpStream::connect(a)).await.map(|r| r.map(drop));
            match answer {
                Ok(Ok(())) => {
                    let me = self.clone();
                    return Ok(pairing::initiate(home, a, |code| me.ask(code)).await?.name);
                }
                Ok(Err(e)) => last = Some(e.to_string()),
                Err(_) => {}
            }
        }
        bail!("PAIR_NO_ANSWER: {}", last.unwrap_or_else(|| "no answer".into()))
    }

    async fn ask(self, code: String) -> Result<bool> {
        let (tx, rx) = oneshot::channel();
        {
            let mut i = self.0.lock().unwrap();
            i.step = Step::Code { code };
            i.decision = Some(tx);
        }
        Ok(timeout(Duration::from_secs(120), rx).await.is_ok_and(|r| r.unwrap_or(false)))
    }

    pub fn decide(&self, yes: bool) {
        let mut i = self.0.lock().unwrap();
        if let (Step::Code { code }, true) = (i.step.clone(), yes) {
            i.step = Step::Confirmed { code };
        }
        if let Some(tx) = i.decision.take() {
            let _ = tx.send(yes);
        }
    }

    fn end(&self, r: Result<String>) {
        let mut i = self.0.lock().unwrap();
        i.found.clear();
        i.step = match r {
            Ok(name) => Step::Done { name },
            Err(e) => Step::Failed { error: format!("{e:#}") },
        };
    }
}

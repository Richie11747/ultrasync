//! Finding devices on the local network with mDNS. Results are only hints:
//! anyone can announce anything, trust comes from TLS.
use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::time::{timeout_at, Instant};
use usync_core::Fingerprint;

const AGENT: &str = "_usync._tcp.local.";
const PAIRING: &str = "_usync-pair._tcp.local.";

/// Announces a service until dropped.
pub struct Announcement(ServiceDaemon);

impl Drop for Announcement {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

#[derive(Clone, Debug)]
pub struct Found {
    pub name: String,
    pub fingerprint: String,
    pub addrs: Vec<SocketAddr>,
}

pub fn announce_agent(name: &str, fp: Fingerprint, port: u16) -> Result<Announcement> {
    announce(AGENT, name, fp, port)
}

pub fn announce_pairing(name: &str, fp: Fingerprint, port: u16) -> Result<Announcement> {
    announce(PAIRING, name, fp, port)
}

fn announce(service: &str, name: &str, fp: Fingerprint, port: u16) -> Result<Announcement> {
    let daemon = ServiceDaemon::new()?;
    let fp = fp.to_string();
    // DNS labels are limited to 63 bytes, so use part of the fingerprint.
    let id = &fp[..16];
    let info = ServiceInfo::new(
        service,
        id,
        &format!("usync-{id}.local."),
        "",
        port,
        &[("name", name), ("fp", fp.as_str())][..],
    )?
    .enable_addr_auto();
    daemon.register(info)?;
    Ok(Announcement(daemon))
}

/// Devices currently waiting for pairing.
pub async fn find_pairing(wait: Duration) -> Result<Vec<Found>> {
    browse(PAIRING, wait, |_| false).await
}

pub async fn find_agent(fp: Fingerprint, wait: Duration) -> Result<Vec<SocketAddr>> {
    let fp = fp.to_string();
    let found = browse(AGENT, wait, |f| f.fingerprint == fp).await?;
    Ok(found.into_iter().filter(|f| f.fingerprint == fp).flat_map(|f| f.addrs).collect())
}

async fn browse(service: &str, wait: Duration, done: impl Fn(&Found) -> bool) -> Result<Vec<Found>> {
    let daemon = ServiceDaemon::new()?;
    let events = daemon.browse(service)?;
    let deadline = Instant::now() + wait;
    let mut found: Vec<Found> = Vec::new();
    while let Ok(Ok(event)) = timeout_at(deadline, events.recv_async()).await {
        let ServiceEvent::ServiceResolved(info) = event else { continue };
        let mut addrs: Vec<SocketAddr> = info
            .get_addresses()
            .iter()
            .map(|a| a.to_ip_addr())
            .filter(|ip| matches!(ip, IpAddr::V4(_)))
            .map(|ip| SocketAddr::new(ip, info.get_port()))
            .collect();
        // Loopback only helps when both agents run on one PC, so try it last.
        addrs.sort_by_key(|a| (a.ip().is_loopback(), *a));
        let text = |k| info.get_property_val_str(k).unwrap_or_default().to_string();
        let f = Found { name: text("name"), fingerprint: text("fp"), addrs };
        found.retain(|o| o.fingerprint != f.fingerprint);
        let stop = done(&f);
        found.push(f);
        if stop {
            break;
        }
    }
    let _ = daemon.shutdown();
    Ok(found)
}

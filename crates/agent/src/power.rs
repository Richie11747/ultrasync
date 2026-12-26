//! Sleep, restart, shut down, and wake up another PC.
use anyhow::{ensure, Context, Result};
use std::{
    io::Error,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    ptr::null_mut,
};
use usync_core::{job::command, protocol::Power, Fingerprint, Home};
use usync_net::links::Links;
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, LUID},
    Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
        TOKEN_QUERY,
    },
    System::{
        Power::SetSuspendState,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

/// Windows gives this right to people who are logged in, but turned off.
fn allow_power() -> Result<()> {
    // SAFETY: the structure is complete, and the handle is checked and closed.
    unsafe {
        let mut token = null_mut();
        ensure!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES, &mut token) != 0, "opening the token: {}", Error::last_os_error());
        let mut id = LUID { LowPart: 0, HighPart: 0 };
        let mut ok = LookupPrivilegeValueW(null_mut(), SE_SHUTDOWN_NAME, &mut id) != 0;
        if ok {
            let one = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: id, Attributes: SE_PRIVILEGE_ENABLED }] };
            // It succeeds also when the right is missing, and says so only there.
            ok = AdjustTokenPrivileges(token, 0, &one, 0, null_mut(), null_mut()) != 0 && GetLastError() == 0;
        }
        let e = Error::last_os_error();
        CloseHandle(token);
        ensure!(ok, "POWER_DENIED: Windows does not let this account do it: {e}");
    }
    Ok(())
}

/// Returns before it happens, so that the answer can still be sent.
pub fn act(p: Power) -> Result<()> {
    allow_power()?;
    let args = match p {
        Power::Sleep => {
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_secs(1));
                // Called directly: through rundll32 the arguments get lost, and the
                // PC could hibernate, from which some do not wake up over the network.
                // SAFETY: no pointers. Returns when the PC is awake again.
                if !unsafe { SetSuspendState(false, false, false) } {
                    eprintln!("sleep: {}", Error::last_os_error());
                }
            });
            return Ok(());
        }
        // Half a minute for someone who sits at that PC to save their work.
        Power::Restart => ["/r", "/t", "30"],
        Power::Shutdown => ["/s", "/t", "30"],
    };
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    command(format!("{system}\\System32\\shutdown.exe")).args(args).spawn().context("starting shutdown.exe")?;
    Ok(())
}

/// Six bytes 0xff and sixteen times the address.
fn packet(mac: [u8; 6]) -> Vec<u8> {
    let mut p = vec![0xff; 6];
    p.extend(std::iter::repeat_n(mac, 16).flatten());
    p
}

/// Sends the signal that wakes a sleeping PC. It works only if waking over the
/// network is on in that PC's BIOS and network card, and nobody answers it.
pub async fn wake(home: &Home, links: &Links, who: Fingerprint) -> Result<()> {
    let macs = links.last_seen(who).map(|s| s.macs).unwrap_or_default();
    ensure!(!macs.is_empty(), "WAKE_UNKNOWN: connect to that PC once first");
    let peer = home.peers()?.into_iter().find(|p| p.fingerprint == who).context("not paired")?;
    let mut to = vec![Ipv4Addr::BROADCAST];
    // With several network cards, only this one reaches the right network.
    if let Ok(IpAddr::V4(ip)) = peer.addr.parse::<SocketAddr>().map(|a| a.ip()) {
        let [a, b, c, _] = ip.octets();
        to.push(Ipv4Addr::new(a, b, c, 255));
    }
    let s = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
    s.set_broadcast(true)?;
    let mut sent = false;
    for _ in 0..3 {
        for mac in &macs {
            for ip in &to {
                sent |= s.send_to(&packet(*mac), (*ip, 9)).await.is_ok();
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    ensure!(sent, "the network did not take the signal");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_packet() {
        let p = packet([1, 2, 3, 4, 5, 6]);
        assert_eq!((p.len(), &p[..8], &p[96..]), (102, &[255, 255, 255, 255, 255, 255, 1, 2][..], &[1, 2, 3, 4, 5, 6][..]));
    }
}

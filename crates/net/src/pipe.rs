//! Connections between parts of UltraSync on one PC that run under different
//! accounts. Windows itself decides who may connect.
use crate::frame;
use anyhow::{bail, ensure, Context, Result};
use serde::de::DeserializeOwned;
use std::{ffi::OsStr, os::windows::{ffi::OsStrExt, io::AsRawHandle}, ptr::null_mut, time::Duration};
use tokio::{
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    time::timeout,
};
use usync_core::account;
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        RevertToSelf, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    },
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, ImpersonateNamedPipeClient},
        Services::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS,
            SERVICE_STATUS_PROCESS,
        },
        Threading::{GetCurrentThread, OpenThreadToken},
    },
};

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain([0]).collect()
}

/// Waits for connections on a name like `UltraSync.UltraSyncWork`.
pub struct Listener {
    name: String,
    allowed: Option<String>,
    next: NamedPipeServer,
}

impl Listener {
    /// `from` is the only account that may connect, or none for this user. Fails
    /// if the name is already taken, so nobody can stand in between.
    pub fn new(name: &str, from: Option<&str>) -> Result<Self> {
        let name = format!(r"\\.\pipe\{name}");
        // We need all rights to open the pipe for the next one who comes.
        let us = account::own()?;
        let allowed = from.map(|from| format!("D:P(A;;GA;;;SY)(A;;GA;;;{us})(A;;GRGW;;;{from})"));
        let next = create(&name, allowed.as_deref(), true).with_context(|| format!("opening {name}"))?;
        Ok(Self { name, allowed, next })
    }

    pub async fn accept(&mut self) -> Result<NamedPipeServer> {
        self.next.connect().await?;
        let next = create(&self.name, self.allowed.as_deref(), false)?;
        Ok(std::mem::replace(&mut self.next, next))
    }
}

/// The first message of a connection, if it really comes from this account.
/// Programs of our own account could connect too, and those may be anything.
pub async fn first<T: DeserializeOwned>(s: &mut NamedPipeServer, from: Option<&str>) -> Result<T> {
    let message = timeout(Duration::from_secs(5), frame::read(s)).await.context("no request")??;
    if let Some(from) = from {
        let who = client(s)?;
        ensure!(who == from, "PART_FALSE: {who} may not ask for anything here");
    }
    Ok(message)
}

/// The account on the other end. Windows knows it only after the first message.
fn client(s: &NamedPipeServer) -> Result<String> {
    // SAFETY: this thread acts as the other account only until it is known, and
    // nothing else runs on it meanwhile. The token is checked and closed.
    unsafe {
        ensure!(ImpersonateNamedPipeClient(s.as_raw_handle()) != 0, "asking who connected: {}", std::io::Error::last_os_error());
        let mut token = null_mut();
        let ok = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) != 0;
        let e = std::io::Error::last_os_error();
        if RevertToSelf() == 0 {
            // Going on under another account could do anything.
            std::process::abort();
        }
        ensure!(ok, "asking who connected: {e}");
        let account = account::of_token(token);
        CloseHandle(token);
        account
    }
}

fn create(name: &str, allowed: Option<&str>, first: bool) -> Result<NamedPipeServer> {
    let mut options = ServerOptions::new();
    options.first_pipe_instance(first).reject_remote_clients(true);
    let Some(allowed) = allowed else { return Ok(options.create(name)?) };
    let mut descriptor = null_mut();
    // SAFETY: Windows allocates the descriptor, which we free after the pipe
    // has made its own copy of it.
    unsafe {
        let ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(allowed).as_ptr(), SDDL_REVISION_1, &mut descriptor, null_mut());
        ensure!(ok != 0, "bad security descriptor {allowed}: {}", std::io::Error::last_os_error());
        let mut a = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor, bInheritHandle: 0 };
        let pipe = options.create_with_security_attributes_raw(name, (&raw mut a).cast());
        LocalFree(descriptor.cast());
        Ok(pipe?)
    }
}

/// Connects to a part of UltraSync by the name from the settings, which says
/// which service has to answer. Only in tests there is no service.
pub async fn part(name: &str) -> Result<NamedPipeClient> {
    connect(name, name.strip_prefix("UltraSync.").filter(|s| !s.starts_with("test."))).await
}

/// Connects to a part of UltraSync. With `service`, only if that service really
/// is on the other end: any program could have opened the name before it.
pub async fn connect(name: &str, service: Option<&str>) -> Result<NamedPipeClient> {
    const BUSY: i32 = 231;
    let full = format!(r"\\.\pipe\{name}");
    let mut tries = 0;
    let pipe = loop {
        match ClientOptions::new().open(&full) {
            Ok(p) => break p,
            // It may be starting just now.
            Err(e) if tries < 50 && (e.raw_os_error() == Some(BUSY) || e.kind() == std::io::ErrorKind::NotFound) => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(e).with_context(|| format!("PART_MISSING: {name} does not answer")),
        }
    };
    if let Some(service) = service {
        let mut there = 0;
        // SAFETY: the pipe is open, and the number is written to our variable.
        let ok = unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut there) };
        if ok == 0 || there == 0 || Some(there) != service_process(service) {
            bail!("PART_FALSE: another program pretends to be {service}");
        }
    }
    Ok(pipe)
}

/// The process that connected. It may have ended since, and what it wrote is
/// still there to be read.
pub fn client_process(s: &NamedPipeServer) -> Option<u32> {
    let mut id = 0;
    // SAFETY: the pipe is open, and the number is written to our variable.
    let ok = unsafe { GetNamedPipeClientProcessId(s.as_raw_handle(), &mut id) };
    (ok != 0 && id != 0).then_some(id)
}

/// The process of a running service.
pub fn service_process(name: &str) -> Option<u32> {
    // SAFETY: all handles are checked and closed, and the size is right.
    unsafe {
        let manager = OpenSCManagerW(null_mut(), null_mut(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return None;
        }
        let service = OpenServiceW(manager, wide(name).as_ptr(), SERVICE_QUERY_STATUS);
        let mut status: SERVICE_STATUS_PROCESS = std::mem::zeroed();
        let mut needed = 0;
        let ok = !service.is_null()
            && QueryServiceStatusEx(service, SC_STATUS_PROCESS_INFO, (&raw mut status).cast(), size_of::<SERVICE_STATUS_PROCESS>() as u32, &mut needed) != 0;
        if !service.is_null() {
            CloseServiceHandle(service);
        }
        CloseServiceHandle(manager);
        (ok && status.dwProcessId != 0).then_some(status.dwProcessId)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_first_owner_gets_the_name_and_strangers_are_refused() {
        let name = format!("UltraSync.test.{}", std::process::id());
        let mut l = Listener::new(&name, None).unwrap();
        assert!(Listener::new(&name, None).is_err());
        let (server, client) = tokio::join!(l.accept(), connect(&name, None));
        let (mut server, mut client) = (server.unwrap(), client.unwrap());
        frame::write(&mut client, &"hello").await.unwrap();
        assert_eq!(frame::read::<String>(&mut server).await.unwrap(), "hello");
        // This test is not the service that it was asked for.
        let (_server, client) = tokio::join!(l.accept(), connect(&name, Some("EventLog")));
        assert!(client.unwrap_err().to_string().contains("PART_FALSE"));

    }

    #[tokio::test]
    async fn the_account_on_the_other_end_is_checked() {
        // Only the service that writes logs may ask here. We may connect, because
        // the pipe is ours, but it must not listen to us.
        const LOG: &str = "S-1-5-80-880578595-1860270145-482643319-2788375705-1540778122";
        let name = format!("UltraSync.test.{}.account", std::process::id());
        let mut l = Listener::new(&name, Some(LOG)).unwrap();
        for (from, good) in [(LOG.to_string(), false), (account::own().unwrap(), true)] {
            let (server, client) = tokio::join!(l.accept(), connect(&name, None));
            let (mut server, mut client) = (server.unwrap(), client.unwrap());
            frame::write(&mut client, &"hello").await.unwrap();
            let got = first::<String>(&mut server, Some(&from)).await;
            assert_eq!(got.is_ok(), good, "{got:?}");
        }
    }
}

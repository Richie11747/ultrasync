//! The three services at work. Windows starts them, also when nobody is logged in.
use crate::{
    limits, lock,
    place::{Part, Place},
    update::Versions,
};
use anyhow::{Context, Result};
use std::{
    ffi::OsString,
    fs::File,
    net::Ipv4Addr,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    net::{windows::named_pipe::NamedPipeServer, TcpListener},
    sync::Notify,
    time::{sleep, sleep_until, Instant},
};
use usync_agent::{inbox::free_folder, manager, power, Act, Hub};
use usync_core::{job, log, protocol::Reply, Home};
use usync_jobs::{
    apart,
    worker::{self, Around},
};
use usync_net::{
    discovery, frame,
    pipe::{self, Listener},
};
use windows_service::{
    define_windows_service,
    service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType},
    service_control_handler::{register, ServiceControlHandlerResult},
    service_dispatcher,
};

/// A new version has this long to reach its owner.
const TRIAL: Duration = Duration::from_secs(120);

/// Whether commands may pass through closed folders, see [`lock`].
static PASS: OnceLock<bool> = OnceLock::new();
static CALL: OnceLock<(Part, Place)> = OnceLock::new();
define_windows_service!(entry, service);

/// Runs one part until Windows stops it. Must be called at the very start of the program.
pub fn run(part: Part, place: Place) -> Result<()> {
    match part {
        // What it starts may change files of its account, so nothing from there counts.
        Part::Worker => {
            log::to_file(&place.work()?.join("logs"), "worker")?;
            let own = place.work()?.join("home");
            let pass = lock::held(&place);
            limits::drop_privileges(pass)?;
            let _ = PASS.set(pass);
            job::protect_us(false)?;
            limits::clean_environment(&own)?;
            limits::help_node(&own)?;
        }
        Part::Receiver => {
            log::to_file(&place.home()?.join("logs"), "receiver")?;
            limits::drop_privileges(true)?;
        }
        Part::Manager => log::to_file(&place.programs()?.join("logs"), "manager")?,
    }
    let name = place.service(part);
    let _ = CALL.set((part, place));
    service_dispatcher::start(name, entry).context("only Windows can start this")
}

fn service(_: Vec<OsString>) {
    let Some((part, place)) = CALL.get() else { return };
    let stop = Arc::new(Notify::new());
    let asked = stop.clone();
    let handler = move |c| match c {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            asked.notify_one();
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = register(place.service(*part), handler) else { return };
    let say = |current_state, controls_accepted, exit_code| {
        let status = ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state,
            controls_accepted,
            exit_code,
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        };
        let _ = handle.set_service_status(status);
    };
    println!("{} starts, version {}", place.service(*part), env!("CARGO_PKG_VERSION"));
    say(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN, ServiceExitCode::NO_ERROR);
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build();
    let result = runtime.context("starting").and_then(|r| {
        let end = r.block_on(async {
            tokio::select! {
                end = work(*part, place) => end,
                _ = stop.notified() => Ok(()),
            }
        });
        // Whatever still runs ends with this process.
        r.shutdown_timeout(Duration::from_secs(3));
        end
    });
    // With an error, Windows starts it again after a while.
    let code = match result {
        Ok(()) => ServiceExitCode::NO_ERROR,
        Err(e) => {
            eprintln!("{e:#}");
            ServiceExitCode::ServiceSpecific(1)
        }
    };
    println!("{} ends", place.service(*part));
    say(ServiceState::Stopped, ServiceControlAccept::empty(), code);
}

async fn work(part: Part, place: &Place) -> Result<()> {
    match part {
        Part::Receiver => receiver(place).await,
        Part::Worker => {
            worker::around(Around { check: closed_disks, clean: limits::end_strays });
            // The other PC may be asleep or closed until the morning.
            job::stay_awake_while(worker::busy);
            let home = Home::open(Some(place.worker()?))?;
            let (pipe, from) = (place.pipe(part), place.account(Part::Receiver));
            tokio::select! {
                r = apart::serve(home, &pipe, Some(&from)) => r,
                e = other_rights(place) => Err(e),
            }
        }
        Part::Manager => manager_part(place).await,
    }
}

/// Waits until this process should have other rights than at its start. It cannot
/// change them itself, so it ends and Windows starts it again.
async fn other_rights(place: &Place) -> anyhow::Error {
    let pass = PASS.get().copied().unwrap_or(false);
    loop {
        sleep(Duration::from_secs(3)).await;
        // A right that is no longer safe does not wait for the end of a command.
        if lock::held(place) != pass && (pass || !worker::busy() && !apart::serving()) {
            return anyhow::anyhow!("starting again, because commands may {} pass through folders", if pass { "no longer" } else { "now" });
        }
    }
}

/// A disk without permissions, or one that was connected later, would be open
/// to commands. Rather nothing runs then.
fn closed_disks() -> Result<()> {
    match limits::open_disk() {
        Some(d) => anyhow::bail!("DISK_OPEN: {}", d.display()),
        None => Ok(()),
    }
}

async fn receiver(place: &Place) -> Result<()> {
    let home = Home::open(Some(place.home()?))?;
    let hub = Hub::new(home.clone())?;
    hub.start()?;
    let tools = place.tools()?;
    tokio::task::spawn_blocking(move || {
        if let Err(e) = usync_jobs::tools::put_own(&tools) {
            eprintln!("programs for commands: {e:#}");
        }
    });
    let (h, files) = (hub.clone(), place.files()?);
    tokio::spawn(async move { take_offers(&h, &files).await });
    tokio::spawn(report(hub.clone()));
    let h = hub.clone();
    // Sleeps when nobody needs it: Windows does that by itself after a while.
    // The worker keeps it awake as long as something runs.
    job::stay_awake_while(move || anyone(&h));
    loop {
        let serve = async {
            let c = home.config()?;
            // The window that was here before may still hold the port for a moment.
            let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, c.port)).await.context("opening the port")?;
            let _name = discovery::announce_agent(&c.name, home.identity()?.fingerprint(), c.port);
            hub.serve(listener).await
        };
        if let Err(e) = serve.await {
            eprintln!("{e:#}");
        }
        sleep(Duration::from_secs(2)).await;
    }
}

fn anyone(hub: &Hub) -> bool {
    hub.home.peers().unwrap_or_default().iter().any(|p| hub.links.online(p.fingerprint))
}

/// There is nobody to ask, and only paired PCs can offer something.
async fn take_offers(hub: &Arc<Hub>, files: &Path) {
    loop {
        for (_, o) in hub.folders.offers() {
            if let Err(e) = hub.folders.accept(&o.folder, &free_folder(files, &o.name)) {
                eprintln!("the folder {}: {e:#}", o.name);
                let _ = hub.folders.decline(&o.folder);
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}

/// Tells the manager that this version works, as soon as it has reached a paired PC.
async fn report(hub: Arc<Hub>) {
    while !anyone(&hub) {
        sleep(Duration::from_secs(1)).await;
    }
    let Ok(Some(name)) = hub.home.config().map(|c| c.manager) else { return };
    if let Err(e) = manager::ask(&name, &Act::Healthy).await {
        eprintln!("{e:#}");
    }
}

/// What the manager has to do after its answer has been sent.
enum Then {
    Nothing,
    /// Start the other two again, with the new version.
    Restart,
    /// End, so that Windows starts us again with the new version.
    End,
}

async fn manager_part(place: &Place) -> Result<()> {
    let versions = Versions::new(place.programs()?);
    versions.tidy();
    // Disks that were connected since the last start.
    lock::before(place);
    limits::close_private(&place.account(Part::Worker));
    let all = place.clone();
    std::thread::spawn(move || lock::keep(&all));
    let from = place.account(Part::Receiver);
    let mut listener = Listener::new(&place.pipe(Part::Manager), Some(&from))?;
    let mut trial = versions.on_trial().then(|| Instant::now() + TRIAL);
    loop {
        let over = async {
            match trial {
                Some(end) => sleep_until(end).await,
                None => std::future::pending().await,
            }
        };
        let mut s = tokio::select! {
            s = listener.accept() => s?,
            _ = over => {
                eprintln!("the new version has not reached its owner, going back");
                trial = None;
                restart(place, || versions.back()).await?;
                continue;
            }
        };
        let receiver = || pipe::service_process(&place.service(Part::Receiver));
        let then = match act(&versions, &mut s, &from, receiver).await {
            Ok(then) => {
                let _ = frame::write(&mut s, &Reply::Ok).await;
                then
            }
            Err(e) => {
                eprintln!("{e:#}");
                let _ = frame::write(&mut s, &Reply::Error(format!("{e:#}"))).await;
                Then::Nothing
            }
        };
        match then {
            Then::Nothing => {}
            Then::Restart => {
                // The answer still has to get to the one who sent the new version.
                sleep(Duration::from_secs(2)).await;
                let begun = restart(place, || versions.swap()).await.inspect_err(|e| eprintln!("{e:#}")).is_ok();
                // If it does not even start, there is nothing to wait for.
                trial = Some(Instant::now() + if begun { TRIAL } else { Duration::ZERO });
            }
            Then::End => {
                // Nobody may connect any more, who would then wait for nothing.
                drop(listener);
                sleep(Duration::from_secs(1)).await;
                anyhow::bail!("starting again with the new version");
            }
        }
    }
}

/// `receiver` tells which process is the receiver now.
async fn act(versions: &Versions, s: &mut NamedPipeServer, from: &str, receiver: impl Fn() -> Option<u32>) -> Result<Then> {
    match pipe::first(s, Some(from)).await? {
        Act::Power(p) => power::act(p)?,
        Act::Healthy if versions.on_trial() => {
            // The old version may have said this about itself just before it was
            // stopped, and its message has waited until now.
            let who = pipe::client_process(s);
            anyhow::ensure!(who.is_some() && who == receiver(), "the old version said that it works, not the new one");
            println!("the new version works");
            versions.keep()?;
            return Ok(Then::End);
        }
        Act::Healthy => {}
        Act::Update { signed, bytes } => {
            anyhow::ensure!(!versions.on_trial(), "UPDATE_RUNS: another version is just being tried");
            anyhow::ensure!(bytes <= manager::MAX_PROGRAM, "this is not UltraSync");
            // Comes through the pipe and not as a file, because nobody else can
            // change what is written here.
            let mut file = tokio::fs::File::from_std(File::create(versions.new_program())?);
            frame::write(s, &Reply::Ok).await?;
            let r = async {
                frame::copy(s, &mut file, bytes).await?;
                drop(file.into_std().await);
                versions.check(&signed, env!("CARGO_PKG_VERSION"))
            };
            if let Err(e) = r.await {
                versions.tidy();
                return Err(e);
            }
            println!("version {} came", signed.version);
            return Ok(Then::Restart);
        }
    }
    Ok(Then::Nothing)
}

/// Stops the other two services, changes their program and starts them again,
/// whatever happened to the change.
async fn restart(place: &Place, change: impl FnOnce() -> Result<()>) -> Result<()> {
    let services = [Part::Worker, Part::Receiver].map(|p| place.service(p));
    let stop = services.clone();
    tokio::task::spawn_blocking(move || stop.iter().try_for_each(|s| crate::install::stop(s))).await??;
    if let Err(e) = change() {
        eprintln!("{e:#}");
    }
    tokio::task::spawn_blocking(move || services.iter().try_for_each(|s| crate::install::start(s))).await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use usync_core::account;

    /// Someone says that the version works and is gone before anyone listens.
    #[tokio::test]
    async fn only_the_new_version_may_say_that_it_works() {
        let d = tempfile::tempdir().unwrap();
        let versions = Versions::new(d.path().into());
        for file in [versions.program(), versions.manager()] {
            fs::write(file, "1").unwrap();
        }
        fs::write(versions.new_program(), "2").unwrap();
        versions.swap().unwrap();
        let us = account::own().unwrap();
        let name = format!("UltraSync.test.{}.healthy", std::process::id());
        let mut l = Listener::new(&name, None).unwrap();
        for (receiver, kept) in [(None, false), (Some(4), false), (Some(std::process::id()), true)] {
            let mut client = pipe::connect(&name, None).await.unwrap();
            frame::write(&mut client, &Act::Healthy).await.unwrap();
            drop(client);
            let mut s = l.accept().await.unwrap();
            let r = act(&versions, &mut s, &us, || receiver).await.map(drop).map_err(|e| format!("{e:#}"));
            assert_eq!((r.is_ok(), versions.on_trial()), (kept, !kept), "{receiver:?}: {r:?}");
        }
    }
}

//! Turns this PC into a silent one, and back. Needs administrator rights.
use crate::{
    limits::{self, set_permissions},
    lock,
    place::{Part, Place, PARTS},
    update::Versions,
};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsStr,
    fs,
    io::Error,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::null_mut,
    time::{Duration, Instant},
};
use usync_core::{config::write_json, job::command, lang::t, Config, Fingerprint, Home};
use windows_service::{
    service::{
        Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl, ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo,
        ServiceSidType, ServiceStartType, ServiceState, ServiceType,
    },
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::{
    Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT},
    System::Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_LOCAL_MACHINE, REG_DWORD, REG_SZ},
};

const SCRIPT: &str = include_str!("../../../scripts/silent-pc.ps1");
/// Values of Windows from before, next to the programs.
const SAVED: &str = "before.json";
/// The list of installed programs in Windows settings.
const PROGRAMS: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall";

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

fn open(service: &str, access: ServiceAccess) -> Result<Option<Service>> {
    const MISSING: i32 = 1060;
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    match manager.open_service(service, access) {
        Ok(s) => Ok(Some(s)),
        Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(MISSING) => Ok(None),
        Err(e) => Err(e).with_context(|| format!("opening the service {service}")),
    }
}

/// Whether this PC is a silent one.
pub fn installed(place: &Place) -> bool {
    open(&place.service(Part::Receiver), ServiceAccess::QUERY_STATUS).is_ok_and(|s| s.is_some())
}

fn wait(s: &Service, for_state: ServiceState, name: &str) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let now = s.query_status()?.current_state;
        if now == for_state {
            return Ok(());
        }
        // A service that ends at once has a reason, which is in its log.
        ensure!(Instant::now() < end, "the service {name} is {now:?} instead of {for_state:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub(crate) fn stop(name: &str) -> Result<()> {
    let Some(s) = open(name, ServiceAccess::QUERY_STATUS | ServiceAccess::STOP)? else { return Ok(()) };
    if s.query_status()?.current_state != ServiceState::Stopped {
        let _ = s.stop();
        wait(&s, ServiceState::Stopped, name)?;
    }
    Ok(())
}

pub(crate) fn start(name: &str) -> Result<()> {
    let s = open(name, ServiceAccess::QUERY_STATUS | ServiceAccess::START)?.with_context(|| format!("there is no service {name}"))?;
    if s.query_status()?.current_state == ServiceState::Stopped {
        s.start::<&OsStr>(&[]).with_context(|| format!("starting {name}"))?;
    }
    wait(&s, ServiceState::Running, name)
}

fn delete(name: &str) -> Result<()> {
    stop(name)?;
    let Some(s) = open(name, ServiceAccess::DELETE)? else { return Ok(()) };
    s.delete().with_context(|| format!("removing the service {name}"))?;
    drop(s);
    // Windows removes it once nobody has it open.
    for _ in 0..50 {
        if open(name, ServiceAccess::QUERY_STATUS)?.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn create(place: &Place, part: Part) -> Result<()> {
    let versions = Versions::new(place.programs()?);
    let (exe, word, display, about) = match part {
        Part::Receiver => (
            versions.program(),
            "receiver",
            place.id().to_string(),
            t("Lets your other PC use this one.", "Umožňuje tvojmu druhému PC používať tento."),
        ),
        Part::Worker => (
            versions.program(),
            "worker",
            format!("{} {}", place.id(), t("(work)", "(práca)")),
            t(
                "Runs commands of your other PC. They can write only to their own folder and cannot reach your home network.",
                "Spúšťa príkazy tvojho druhého PC. Zapisujú len do svojho priečinka a nedostanú sa do domácej siete.",
            ),
        ),
        Part::Manager => (
            versions.manager(),
            "manager",
            format!("{} {}", place.id(), t("(administration)", "(správa)")),
            t("Puts this PC to sleep and installs signed new versions.", "Uspáva tento PC a inštaluje podpísané nové verzie."),
        ),
    };
    let name = place.service(part);
    let info = ServiceInfo {
        name: name.clone().into(),
        display_name: display.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: ["service", word, "--id", place.id()].map(Into::into).to_vec(),
        dependencies: vec![],
        // Windows makes this account for the service, without any password.
        account_name: (part != Part::Manager).then(|| format!("NT SERVICE\\{name}").into()),
        account_password: None,
    };
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)
        .context("ADMIN_NEEDED: this needs administrator rights")?;
    let s = manager.create_service(&info, ServiceAccess::all()).with_context(|| format!("creating the service {name}"))?;
    s.set_description(about)?;
    // The worker may write only where its account is named, not wherever everyone may.
    s.set_config_service_sid_info(if part == Part::Worker { ServiceSidType::Restricted } else { ServiceSidType::Unrestricted })?;
    let again = |secs| ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(secs) };
    s.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(3600)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![again(1), again(5), again(60)]),
    })?;
    // Also when it ends with an error by itself.
    s.set_failure_actions_on_non_crash_failures(true)?;
    Ok(())
}

fn script(args: &[(&str, &OsStr)]) -> Result<()> {
    // Passed as variables, so that no path can break the quoting.
    let line = "$p = @{}; Get-ChildItem Env:USYNC_ARG_* | ForEach-Object { $p[$_.Name.Substring(10)] = $_.Value }
        if ($p.Port) { $p.Port = [int[]]$p.Port.Split(',') }";
    let out = command("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &format!("{line}\n& {{\n{SCRIPT}\n}} @p")])
        .envs(args.iter().map(|(k, v)| (format!("USYNC_ARG_{k}"), v)))
        .output()
        .context("starting PowerShell")?;
    print!("{}", String::from_utf8_lossy(&out.stdout));
    ensure!(out.status.success(), "setting up Windows: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

/// Who may do what in the folders. `BA` are administrators, `SY` is Windows
/// itself, `IU` are people who sit at this PC, `0x1301bf` is to read and change.
fn permissions(place: &Place) -> Result<Vec<(PathBuf, String)>> {
    let (receiver, worker) = (place.account(Part::Receiver), place.account(Part::Worker));
    let admins = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
    Ok(vec![
        // Only passing through.
        (place.root()?, format!("{admins}(A;;FRFX;;;{receiver})(A;;FRFX;;;{worker})(A;;FRFX;;;IU)")),
        (place.home()?, format!("{admins}(A;OICI;0x1301bf;;;{receiver})")),
        (place.worker()?, format!("{admins}(A;OICI;FRFX;;;{worker})")),
        (place.work()?, format!("{admins}(A;OICI;0x1301bf;;;{worker})")),
        (place.tools()?, format!("{admins}(A;OICI;0x1301bf;;;{receiver})(A;OICI;FRFX;;;{worker})")),
        (place.files()?, format!("{admins}(A;OICI;0x1301bf;;;{receiver})(A;OICI;FRFX;;;IU)")),
    ])
}

/// Makes the folders. Anyone may create something in `C:\ProgramData`, so what is
/// already there counts only if an administrator made it.
fn folders(place: &Place) -> Result<()> {
    for (path, sddl) in permissions(place)? {
        if path.exists() {
            ensure!(limits::made_by_administrator(&path)?, "FOLDER_TAKEN: {} is not from UltraSync, move it away first", path.display());
            set_permissions(&path, &sddl)?;
        } else {
            limits::create_closed(&path, &sddl)?;
        }
    }
    Ok(())
}

fn settings(place: &Place, from: &Path) -> Result<Config> {
    let old = Home::open(Some(from.into()))?;
    let peers = old.peers()?;
    ensure!(!peers.is_empty(), "NOT_PAIRED");
    let c = old.config()?;
    // The same keys, so the other PC recognizes this one.
    old.identity()?;
    let home = place.home()?;
    for file in ["identity.json", "peers.json"] {
        fs::copy(from.join(file), home.join(file)).with_context(|| format!("copying {file}"))?;
    }
    let config = Config {
        name: c.name,
        port: c.port,
        pair_port: c.pair_port,
        helper: true,
        inbox: Some(place.files()?),
        tools: Some(place.tools()?),
        worker: Some(place.pipe(Part::Worker)),
        manager: Some(place.pipe(Part::Manager)),
        ..Default::default()
    };
    Home::open(Some(home))?.save_config(&config)?;
    let worker = Config { name: config.name.clone(), helper: true, work: Some(place.work()?), tools: config.tools.clone(), ..Default::default() };
    Home::open(Some(place.worker()?))?.save_config(&worker)?;
    let owners: Vec<Fingerprint> = peers.iter().map(|p| p.fingerprint).collect();
    write_json(&Versions::new(place.programs()?).owners(), &owners)?;
    Ok(config)
}

/// So that people find it among other programs and can remove it there.
fn list_program(place: &Place, on: bool) -> Result<()> {
    let key = wide(format!("{PROGRAMS}\\{}", place.id()));
    if !on {
        // SAFETY: the text ends with a zero.
        unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, key.as_ptr()) };
        return Ok(());
    }
    let exe = Versions::new(place.programs()?).program();
    let texts = [
        ("DisplayName", format!("{} {}", place.id(), t("(silent PC)", "(tichý pomocník)"))),
        ("DisplayVersion", env!("CARGO_PKG_VERSION").into()),
        ("DisplayIcon", exe.display().to_string()),
        ("Publisher", "UltraSync".into()),
        ("UninstallString", format!("\"{}\" service remove --id {}", exe.display(), place.id())),
    ];
    for (name, text) in texts {
        let text = wide(text);
        // SAFETY: the size is that of the text with its zero.
        let code = unsafe { RegSetKeyValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), wide(name).as_ptr(), REG_SZ, text.as_ptr().cast(), (text.len() * 2) as u32) };
        ensure!(code == 0, "listing the program: {}", Error::from_raw_os_error(code as i32));
    }
    let yes = 1u32;
    for name in ["NoModify", "NoRepair"] {
        // SAFETY: a number of four bytes.
        unsafe { RegSetKeyValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), wide(name).as_ptr(), REG_DWORD, (&raw const yes).cast(), 4) };
    }
    Ok(())
}

/// What a part has written so far.
fn log(place: &Place, part: Part) -> String {
    let (dir, name) = match part {
        Part::Receiver => (place.home(), "receiver"),
        Part::Worker => (place.work(), "worker"),
        Part::Manager => (place.programs(), "manager"),
    };
    dir.ok().and_then(|d| fs::read_to_string(d.join("logs").join(format!("{name}.log"))).ok()).unwrap_or_default()
}

/// Tests can leave out steps, to find out more at once.
fn skipped(step: &str) -> bool {
    cfg!(debug_assertions) && std::env::var("USYNC_SKIP").is_ok_and(|s| s.split(',').any(|x| x == step))
}

/// `from` is the home of the UltraSync that this PC has had so far. With `wake`,
/// the network card may wake this PC; it loses its connection for a moment.
pub fn install(place: &Place, from: &Path, wake: bool) -> Result<()> {
    // Nothing may be left of an attempt that did not work.
    let r = install_all(place, from, wake);
    if r.is_err() {
        // These go with everything else.
        PARTS.iter().for_each(|p| eprint!("{}", log(place, *p)));
        if let Err(e) = remove(place) {
            eprintln!("{e:#}");
        }
    }
    r
}

fn install_all(place: &Place, from: &Path, wake: bool) -> Result<()> {
    // Asked first: without these rights nothing below would work.
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CREATE_SERVICE).context("ADMIN_NEEDED: this needs administrator rights")?;
    for part in PARTS {
        delete(&place.service(part))?;
    }
    let programs = place.programs()?;
    fs::create_dir_all(&programs)?;
    let versions = Versions::new(programs.clone());
    let me = std::env::current_exe()?;
    for to in [versions.program(), versions.manager()] {
        fs::copy(&me, &to).with_context(|| format!("writing {}", to.display()))?;
    }
    folders(place)?;
    let config = settings(place, from)?;
    for part in PARTS {
        create(place, part)?;
    }
    let worker = place.account(Part::Worker);
    limits::close_private(&worker);
    let ports = config.port.to_string();
    let saved = programs.join(SAVED);
    let (program, name) = (versions.program(), place.service(Part::Worker));
    let group = ("Group", OsStr::new(place.id()));
    if !skipped("network") {
        script(&[
            ("Do", "network".as_ref()),
            group,
            ("Program", program.as_ref()),
            ("Worker", worker.as_ref()),
            ("WorkerName", name.as_ref()),
            ("Port", ports.as_ref()),
        ])?;
    }
    let mut power = vec![("Do", "power".as_ref()), group, ("Saved", saved.as_ref())];
    if wake {
        power.push(("Wake", "yes".as_ref()));
    }
    if !skipped("power") {
        script(&power)?;
    }
    list_program(place, true)?;
    for part in PARTS {
        start(&place.service(part))?;
    }
    // A service that cannot work ends soon after it has started.
    std::thread::sleep(Duration::from_secs(2));
    for part in PARTS {
        let name = place.service(part);
        let s = open(&name, ServiceAccess::QUERY_STATUS)?.context("the service is gone")?;
        let said = log(place, part);
        ensure!(s.query_status()?.current_state == ServiceState::Running, "the service {name} has ended: {}", said.lines().last().unwrap_or("no message"));
    }
    Ok(())
}

/// Files that other PCs sent stay, everything else goes. Tries all steps even if
/// one of them fails, and then reports the first failure.
pub fn remove(place: &Place) -> Result<()> {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CREATE_SERVICE).context("ADMIN_NEEDED: this needs administrator rights")?;
    let programs = place.programs()?;
    let worker = place.account(Part::Worker);
    let mut first = Ok(());
    let mut keep = |r: Result<()>| {
        if let Err(e) = &r {
            eprintln!("{e:#}");
        }
        if first.is_ok() {
            first = r;
        }
    };
    // The manager goes first, or it could start the others again.
    for part in PARTS {
        keep(delete(&place.service(part)));
    }
    limits::open_private(&worker);
    keep(lock::undo(place));
    keep(script(&[("Do", "undo".as_ref()), ("Group", place.id().as_ref()), ("Saved", programs.join(SAVED).as_ref())]));
    keep(list_program(place, false));
    for dir in [place.home()?, place.worker()?, place.work()?, place.tools()?] {
        keep(remove_folder(&dir));
    }
    // Fails if something is in it, and then it stays for people.
    let files = place.files()?;
    if fs::remove_dir(&files).is_err() && files.exists() {
        keep(set_permissions(&files, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;BU)"));
        keep(set_permissions(&place.root()?, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;FRFX;;;BU)"));
    } else {
        let _ = fs::remove_dir(place.root()?);
    }
    let mut stay = vec![];
    for account in [Part::Receiver, Part::Worker].map(|p| place.account(p)) {
        match limits::remove_profile(&account) {
            Ok(true) => {}
            Ok(false) => stay.push(account),
            Err(e) => keep(Err(e)),
        }
    }
    if !stay.is_empty() {
        println!("Windows removes them when it starts the next time");
        keep(script(&[("Do", "later".as_ref()), ("Group", place.id().as_ref()), ("Accounts", stay.join(",").as_ref())]));
    }
    if remove_folder(&programs).is_err() {
        // This very program may run from there.
        for e in fs::read_dir(&programs).into_iter().flatten().flatten().map(|e| e.path()).chain([programs]) {
            // SAFETY: the text ends with a zero, and no new name means removal.
            unsafe { MoveFileExW(wide(e).as_ptr(), null_mut(), MOVEFILE_DELAY_UNTIL_REBOOT) };
        }
    }
    first
}

fn remove_folder(dir: &Path) -> Result<()> {
    for i in 0..20 {
        match fs::remove_dir_all(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(250)),
            _ => return Ok(()),
        }
        // Usually someone has a file open for a moment. If not, it is locked.
        if i == 10 {
            limits::take_over(dir)?;
        }
    }
    match first_left(dir) {
        Some((path, e)) => Err(e).with_context(|| format!("{} cannot be removed", path.display())),
        None => Ok(()),
    }
}

/// The first thing that cannot be removed, and why.
fn first_left(path: &Path) -> Option<(PathBuf, Error)> {
    let e = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Ok(m) if m.is_dir() => {
            let inside = match fs::read_dir(path) {
                Ok(all) => all.flatten().find_map(|e| first_left(&e.path())),
                Err(e) => Some((path.into(), e)),
            };
            if inside.is_some() {
                return inside;
            }
            fs::remove_dir(path).err()
        }
        _ => fs::remove_file(path).err(),
    };
    e.map(|e| (path.into(), e))
}

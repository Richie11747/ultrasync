//! Changes to this PC that the user asks for: firewall and shortcuts.
use anyhow::{ensure, Context, Result};
use std::{ffi::OsStr, path::{Path, PathBuf}, process::ExitStatus};
use usync_core::{
    config::{read_json, write_json},
    job::command,
    lang::t,
    paths, Home,
};

/// What came out of turning this PC into a silent one or back.
const SILENT: &str = "silent.json";
const FIREWALL: &str = include_str!("../../../scripts/allow-firewall.ps1");

fn powershell(script: &str, env: &[(&str, &OsStr)]) -> Result<ExitStatus> {
    command("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script])
        // Passed as variables, so that no path can break the quoting.
        .env("USYNC_EXE", std::env::current_exe()?)
        .envs(env.iter().copied())
        .status()
        .context("starting PowerShell")
}

/// Runs this program with administrator rights, for which Windows asks the
/// user. False if the user declined or it failed.
fn elevate(args: &str) -> Result<bool> {
    let status = powershell(
        "try { $p = Start-Process -FilePath $env:USYNC_EXE -ArgumentList $env:USYNC_ARGS -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ErrorAction Stop }
        catch { exit 1 }
        exit $p.ExitCode",
        &[("USYNC_ARGS", args.as_ref())],
    )?;
    Ok(status.success())
}

pub fn elevate_firewall() -> Result<bool> {
    elevate("firewall")
}

/// Turns this PC into a silent one or back. Windows asks the user once.
pub fn silent(home: &Home, on: bool) -> Result<()> {
    let note = home.path().join(SILENT);
    let _ = std::fs::remove_file(&note);
    // Windows does not allow quotes in names of folders.
    let done = elevate(&format!("--home \"{}\" service {}", home.path().display(), if on { "install" } else { "remove" }))?;
    let error: Option<String> = read_json::<Option<String>>(&note)?.flatten();
    ensure!(done, "{}", error.unwrap_or_else(|| "ADMIN_DECLINED".into()));
    // The services start by themselves, and nobody sends anything from a silent PC.
    let shortcuts = Shortcut::Startup.set(!on && home.config()?.helper).and_then(|()| if on { Shortcut::SendTo.set(false) } else { Ok(()) });
    if let Err(e) = shortcuts {
        eprintln!("{e:#}");
    }
    Ok(())
}

/// Leaves the result for [`silent`], which waits for it in another process.
pub fn note_silent(home: &Home, r: &Result<()>) {
    let _ = write_json(&home.path().join(SILENT), &r.as_ref().err().map(|e| format!("{e:#}")));
}

/// Needs administrator rights. Covers both programs in this folder.
pub fn firewall() -> Result<()> {
    let exe = std::env::current_exe()?;
    let both = ["UltraSync.exe", "usync.exe"].map(|n| exe.with_file_name(n));
    let list: Vec<_> = both.iter().map(|p| p.as_path()).filter(|p| p.exists() && *p != exe).chain([exe.as_path()]).collect();
    let quoted: Vec<_> = list.iter().map(|p: &&Path| format!("'{}'", p.to_string_lossy().replace('\'', "''"))).collect();
    let status = powershell(&format!("& {{\n{FIREWALL}\n}} -Usync {}", quoted.join(",")), &[])?;
    ensure!(status.success(), "the firewall rule was not created; run this as administrator");
    Ok(())
}

/// Shortcuts to this program, which users can see and delete.
#[derive(Clone, Copy)]
pub enum Shortcut {
    /// Starts it with Windows.
    Startup,
    /// "Send to" in the menu of files in Explorer.
    SendTo,
}

impl Shortcut {
    fn path(self) -> Option<PathBuf> {
        Some(match self {
            Self::Startup => paths::startup()?.join("usync.lnk"),
            Self::SendTo => paths::send_to()?.join(t("Other PC (UltraSync).lnk", "Druhý PC (UltraSync).lnk")),
        })
    }

    pub fn exists(self) -> bool {
        self.path().is_some_and(|p| p.exists())
    }

    pub fn set(self, on: bool) -> Result<()> {
        let path = self.path().context("Windows does not say where this folder is")?;
        if !on {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).context("removing the shortcut"),
                _ => Ok(()),
            };
        }
        let args = match self {
            Self::Startup => "app --hidden",
            Self::SendTo => "send",
        };
        let status = powershell(
            "$ErrorActionPreference = 'Stop'
            $l = (New-Object -ComObject WScript.Shell).CreateShortcut($env:USYNC_LINK)
            $l.TargetPath = $env:USYNC_EXE
            $l.Arguments = $env:USYNC_ARGS
            $l.Save()",
            &[("USYNC_LINK", path.as_os_str()), ("USYNC_ARGS", args.as_ref())],
        )?;
        ensure!(status.success() && path.exists(), "the shortcut was not created");
        Ok(())
    }
}

/// Opens a terminal in which a session of Claude Code goes on.
pub fn continue_session(dir: &Path, session: &str, say: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_CONSOLE};
    std::process::Command::new("powershell.exe")
        // Passed as variables, so that no text can break the quoting.
        .args(["-NoLogo", "-NoExit", "-ExecutionPolicy", "Bypass", "-Command", "claude --resume $env:USYNC_SESSION $env:USYNC_SAY"])
        .env("USYNC_SESSION", session)
        .env("USYNC_SAY", say.replace('"', "'"))
        .current_dir(dir)
        .creation_flags(CREATE_NEW_CONSOLE | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .context("starting PowerShell")?;
    Ok(())
}

//! Changes to this PC that the user asks for: firewall and shortcuts.
use anyhow::{ensure, Context, Result};
use std::{ffi::OsStr, path::{Path, PathBuf}, process::ExitStatus};
use usync_core::{job::command, lang::t, paths};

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

/// Asks for administrator rights. False if the user declined or it failed.
pub fn elevate_firewall() -> Result<bool> {
    let status = powershell(
        "try { $p = Start-Process -FilePath $env:USYNC_EXE -ArgumentList 'firewall' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ErrorAction Stop }
        catch { exit 1 }
        exit $p.ExitCode",
        &[],
    )?;
    Ok(status.success())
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

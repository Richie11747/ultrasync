//! Changes to this PC that the user asks for: firewall, start with Windows,
//! programs that some functions need.
use anyhow::{ensure, Context, Result};
use std::{path::Path, process::ExitStatus};
use usync_core::{job::command, lang::t, paths};

const FIREWALL: &str = include_str!("../../../scripts/allow-firewall.ps1");
/// Packages in winget.
pub const RUNTIME: &str = "Microsoft.VCRedist.2015+.x64";
pub const FFMPEG: &str = "Gyan.FFmpeg";
const SHORTCUT: &str = "usync.lnk";

fn powershell(script: &str) -> Result<ExitStatus> {
    command("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script])
        // Passed as a variable, so that no path can break the quoting.
        .env("USYNC_EXE", std::env::current_exe()?)
        .status()
        .context("starting PowerShell")
}

/// Asks for administrator rights. False if the user declined or it failed.
pub fn elevate_firewall() -> Result<bool> {
    let status = powershell(
        "try { $p = Start-Process -FilePath $env:USYNC_EXE -ArgumentList 'firewall' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ErrorAction Stop }
        catch { exit 1 }
        exit $p.ExitCode",
    )?;
    Ok(status.success())
}

/// Needs administrator rights. Covers both programs in this folder.
pub fn firewall() -> Result<()> {
    let exe = std::env::current_exe()?;
    let both = ["UltraSync.exe", "usync.exe"].map(|n| exe.with_file_name(n));
    let list: Vec<_> = both.iter().map(|p| p.as_path()).filter(|p| p.exists() && *p != exe).chain([exe.as_path()]).collect();
    let quoted: Vec<_> = list.iter().map(|p: &&Path| format!("'{}'", p.to_string_lossy().replace('\'', "''"))).collect();
    let status = powershell(&format!("& {{\n{FIREWALL}\n}} -Usync {}", quoted.join(",")))?;
    ensure!(status.success(), "the firewall rule was not created; run this as administrator");
    Ok(())
}

/// A shortcut in the Startup folder, which users can see and delete.
pub fn autostart(on: bool) -> Result<()> {
    let status = powershell(if on {
        "$ErrorActionPreference = 'Stop'
        $l = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path ([Environment]::GetFolderPath('Startup')) 'usync.lnk'))
        $l.TargetPath = $env:USYNC_EXE
        if ($env:USYNC_EXE -like '*UltraSync.exe') { $l.Arguments = 'app --hidden' } else { $l.Arguments = 'agent'; $l.WindowStyle = 7 }
        $l.Save()"
    } else {
        "$ErrorActionPreference = 'Stop'
        $l = Join-Path ([Environment]::GetFolderPath('Startup')) 'usync.lnk'
        if (Test-Path -LiteralPath $l) { Remove-Item -LiteralPath $l }"
    })?;
    ensure!(status.success(), "changing the Startup folder failed");
    Ok(())
}

pub fn starts_with_windows() -> bool {
    paths::startup().is_some_and(|d| d.join(SHORTCUT).exists())
}

/// Installs a package with winget. The caller has asked the user.
pub fn install(id: &str) -> Result<()> {
    let status = command("winget.exe")
        .args(["install", "--exact", "--id", id, "--source", "winget"])
        .args(["--accept-source-agreements", "--accept-package-agreements", "--disable-interactivity"])
        .status()
        .context(t(
            "winget is missing. Install \"App Installer\" from the Microsoft Store and repeat this step",
            "Chýba winget. Nainštaluj \"Inštalátor aplikácií\" (App Installer) z Microsoft Store a krok zopakuj",
        ))?;
    ensure!(status.success(), "winget ended with {status}");
    Ok(())
}

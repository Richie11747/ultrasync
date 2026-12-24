//! Prepares a PC in one go, and starts the agent with Windows if wanted.
use crate::menu::{ask, elevate_firewall, powershell};
use anyhow::{ensure, Context, Result};
use std::process::Command;
use usync_core::Home;
use usync_jobs::program;

fn yes(question: &str) -> Result<bool> {
    let a = ask(&format!("{question} [Y/n] "))?.context("no answer")?.to_lowercase();
    Ok(matches!(a.as_str(), "" | "y" | "yes" | "a" | "ano" | "áno"))
}

pub fn run(home: &Home) -> Result<()> {
    println!("Step 1 of 4: firewall. Windows will ask for administrator rights.");
    if !elevate_firewall()?.success() {
        println!("  ! The other PC cannot connect to this one until this works.");
    }
    println!("\nStep 2 of 4: Visual C++ runtime, needed for AI models.");
    install("Microsoft.VCRedist.2015+.x64", "the runtime", || usync_ai::engine::check_runtime().is_ok())?;
    println!("\nStep 3 of 4: ffmpeg, needed for videos and pictures.");
    install("Gyan.FFmpeg", "ffmpeg (more than 100 MB)", || program::find("ffmpeg").is_ok())?;
    println!("\nStep 4 of 4: the role of this PC.");
    if yes("Should this PC help the other one? It will then start usync with Windows, not go to sleep by itself, and run ffmpeg for the other PC.")? {
        match program::allow(home, "ffmpeg") {
            Ok(_) => println!("The other PC may use ffmpeg here."),
            Err(e) => println!("  ! {e:#}"),
        }
        autostart(true)?;
        println!("\nThe other PC can also run any command here, for example builds and tests.");
        println!("Allow this only if nobody else uses that PC: it gives full control of your account here.");
        let on = ask("Allow all commands? [y/N] ")?.unwrap_or_default().to_lowercase();
        let mut config = home.config()?;
        config.commands = matches!(on.as_str(), "y" | "yes" | "a" | "ano" | "áno");
        home.save_config(&config)?;
        println!("{}", if config.commands { "Allowed." } else { "Not allowed. Change it with: usync commands on" });
    }
    println!("\nSetup finished. Check of this PC:");
    crate::doctor::run()
}

fn install(id: &str, name: &str, present: impl Fn() -> bool) -> Result<()> {
    if present() {
        println!("Already installed.");
        return Ok(());
    }
    if !yes(&format!("Install {name} with winget and accept its license?"))? {
        return Ok(());
    }
    let status = Command::new("winget.exe")
        .args(["install", "--exact", "--id", id, "--accept-source-agreements", "--accept-package-agreements"])
        .status();
    if status.is_err() {
        println!("  ! winget is missing. Install \"App Installer\" from the Microsoft Store and repeat this step.");
    } else if !present() {
        println!("  ! {name} is still missing, see the messages above.");
    }
    Ok(())
}

/// A minimized shortcut in the Startup folder, which users can see and delete.
pub fn autostart(on: bool) -> Result<()> {
    let status = powershell(if on {
        "$ErrorActionPreference = 'Stop'
        $l = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path ([Environment]::GetFolderPath('Startup')) 'usync.lnk'))
        $l.TargetPath = $env:USYNC_EXE; $l.Arguments = 'agent'; $l.WindowStyle = 7; $l.Save()"
    } else {
        "$ErrorActionPreference = 'Stop'
        $l = Join-Path ([Environment]::GetFolderPath('Startup')) 'usync.lnk'
        if (Test-Path -LiteralPath $l) { Remove-Item -LiteralPath $l }"
    })?;
    ensure!(status.success(), "changing the Startup folder failed");
    println!("{}", if on { "This PC will be available after every sign-in." } else { "usync no longer starts with Windows." });
    Ok(())
}

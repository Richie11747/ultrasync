//! Shown when usync.exe is started without a command, e.g. by double click.
//! Each choice runs the normal command in a child process.
use anyhow::{Context, Result};
use std::{
    io::Write,
    path::Path,
    process::{Command, ExitStatus},
};

const FIREWALL: &str = include_str!("../../../scripts/allow-firewall.ps1");

const MENU: &str = "
  UltraSync: two Windows PCs, one small cluster

  First time, on both PCs:
    1  Set up this PC
    2  Pair: wait for the other PC      (on the PC that helps)
    3  Pair: look for the other PC      (on your main PC)

  Every time:
    4  Be available to the other PC     (keep this window open)
    5  Check this PC
    6  Show the other PC and measure the connection
    7  Download an AI model
    8  Run an AI model
    9  Convert videos
   10  Start usync with Windows: on or off
   11  Run a command on the other PC

    0  Exit
";

pub async fn run(home: &Path) -> Result<()> {
    // Ctrl+C should end the running command and return to the menu.
    tokio::spawn(async { while tokio::signal::ctrl_c().await.is_ok() {} });
    loop {
        println!("{MENU}");
        let Some(choice) = ask("Choice: ")? else { return Ok(()) };
        let done = match choice.as_str() {
            "1" => usync(home, &["setup"]),
            // The PC that waited is the helper, so it goes on to help.
            "2" => usync(home, &["pair", "--listen"]).and_then(|s| if s.success() { usync(home, &["agent"]) } else { Ok(s) }),
            "3" => {
                let ip = ask("IP address of the other PC (Enter to search): ")?.unwrap_or_default();
                usync(home, if ip.is_empty() { vec!["pair"] } else { vec!["pair", &ip] }.as_slice())
            }
            "4" => usync(home, &["agent"]),
            "5" => usync(home, &["doctor"]),
            "6" => usync(home, &["status"]).and_then(|s| if s.success() { usync(home, &["bench"]) } else { Ok(s) }),
            "7" => {
                let repo = ask("Hugging Face repository (for example Qwen/Qwen3-30B-A3B-GGUF): ")?.unwrap_or_default();
                let file = ask("File name (Enter to list them): ")?.unwrap_or_default();
                usync(home, if file.is_empty() { vec!["pull", &repo] } else { vec!["pull", &repo, &file] }.as_slice())
            }
            "8" => {
                let model = ask("Model name or path: ")?.unwrap_or_default();
                let layers = ask("Layers on the other PC (Enter to decide automatically): ")?.unwrap_or_default();
                usync(home, if layers.is_empty() { vec!["serve", &model] } else { vec!["serve", &model, "--peer-layers", &layers] }.as_slice())
            }
            "9" => {
                let video = ask("Video or a folder with videos (drag it into this window): ")?.unwrap_or_default();
                let best = ask("Fastest way with the graphics chip? n = slightly better quality, much slower [Y/n] ")?.unwrap_or_default();
                usync(home, if best.eq_ignore_ascii_case("n") { vec!["video", &video, "--quality"] } else { vec!["video", &video] }.as_slice())
            }
            "11" => {
                let dir = ask("Project folder (drag it into this window): ")?.unwrap_or_default();
                let line = ask("Command: ")?.unwrap_or_default();
                usync(home, &["run", "--dir", &dir, "--", &line])
            }
            "10" => {
                let state = ask("on or off: ")?.unwrap_or_default();
                usync(home, &["autostart", &state])
            }
            "0" => return Ok(()),
            _ => continue,
        };
        if let Err(e) = done {
            println!("{e:#}");
        }
        if ask("\nPress Enter to return to the menu.")?.is_none() {
            return Ok(());
        }
    }
}

/// `None` when there is no more input.
pub fn ask(prompt: &str) -> Result<Option<String>> {
    print!("{prompt}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    let n = std::io::stdin().read_line(&mut line)?;
    // Paths copied in Explorer come with quotes.
    Ok((n > 0).then(|| line.trim().trim_matches('"').to_string()))
}

fn usync(home: &Path, args: &[&str]) -> Result<ExitStatus> {
    Command::new(std::env::current_exe()?).arg("--home").arg(home).args(args).status().context("starting usync")
}

pub fn powershell(command: &str) -> Result<ExitStatus> {
    Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", command])
        // Passed as a variable, so that no path can break the quoting.
        .env("USYNC_EXE", std::env::current_exe()?)
        .status()
        .context("starting PowerShell")
}

pub fn elevate_firewall() -> Result<ExitStatus> {
    powershell("$p = Start-Process -FilePath $env:USYNC_EXE -ArgumentList 'firewall' -Verb RunAs -Wait -PassThru; if ($p.ExitCode -eq 0) { 'Allowed.' } else { 'Failed.' }; exit $p.ExitCode")
}

/// Needs administrator rights.
pub fn firewall() -> Result<()> {
    let status = powershell(&format!("& {{\n{FIREWALL}\n}} -Usync $env:USYNC_EXE"))?;
    anyhow::ensure!(status.success(), "the firewall rule was not created; run this as administrator");
    Ok(())
}

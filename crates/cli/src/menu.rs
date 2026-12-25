//! Shown when usync.exe is started without a command, e.g. by double click.
//! Each choice runs the normal command in a child process.
use usync_core::lang::{is_yes, t};
use anyhow::{Context, Result};
use std::{
    io::Write,
    path::Path,
    process::ExitStatus,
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
   12  Background tasks on the other PC
   13  Update usync

    0  Exit
";

const MENU_SK: &str = "
  UltraSync: dva Windows PC, jeden malý cluster

  Prvýkrát, na oboch PC:
    1  Nastaviť tento PC
    2  Spárovať: čakať na druhý PC      (na PC, ktorý pomáha)
    3  Spárovať: nájsť druhý PC         (na hlavnom PC)

  Bežné používanie:
    4  Byť k dispozícii druhému PC      (okno nechaj otvorené)
    5  Skontrolovať tento PC
    6  Ukázať druhý PC a zmerať spojenie
    7  Stiahnuť AI model
    8  Spustiť AI model
    9  Premeniť videá na MP4
   10  Spúšťať usync s Windowsom: zapnúť alebo vypnúť
   11  Spustiť príkaz na druhom PC
   12  Úlohy na pozadí na druhom PC
   13  Aktualizovať usync

    0  Koniec
";

pub async fn run(home: &Path) -> Result<()> {
    // Ctrl+C should end the running command and return to the menu.
    tokio::spawn(async { while tokio::signal::ctrl_c().await.is_ok() {} });
    loop {
        println!("{}", t(MENU, MENU_SK));
        let Some(choice) = ask(t("Choice: ", "Voľba: "))? else { return Ok(()) };
        if choice == "0" {
            return Ok(());
        }
        match choose(home, &choice) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => println!("{e:#}"),
        }
        if ask(t("\nPress Enter to return to the menu.", "\nStlač Enter pre návrat do menu."))?.is_none() {
            return Ok(());
        }
    }
}

/// Returns false for an unknown choice.
fn choose(home: &Path, choice: &str) -> Result<bool> {
    let usync = |args: &[&str]| -> Result<ExitStatus> {
        usync_core::job::command(std::env::current_exe()?).arg("--home").arg(home).args(args).status().context("starting usync")
    };
    let line = |en, sk| -> Result<String> { Ok(ask(t(en, sk))?.unwrap_or_default()) };
    match choice {
        "1" => usync(&["setup"])?,
        // The PC that waited is the helper, so it goes on to help.
        "2" => match usync(&["pair", "--listen"])? {
            s if s.success() => usync(&["agent"])?,
            s => s,
        },
        "3" => {
            let ip = line("IP address of the other PC (Enter to search): ", "IP adresa druhého PC (Enter = nájsť automaticky): ")?;
            if ip.is_empty() { usync(&["pair"])? } else { usync(&["pair", &ip])? }
        }
        "4" => usync(&["agent"])?,
        "5" => usync(&["doctor"])?,
        "6" => match usync(&["status"])? {
            s if s.success() => usync(&["bench"])?,
            s => s,
        },
        "7" => {
            let repo = line(
                "Hugging Face repository (for example Qwen/Qwen3-30B-A3B-GGUF): ",
                "Repozitár na Hugging Face (napríklad Qwen/Qwen3-30B-A3B-GGUF): ",
            )?;
            let file = line("File name (Enter to list them): ", "Názov súboru (Enter = ukázať zoznam): ")?;
            if file.is_empty() { usync(&["pull", &repo])? } else { usync(&["pull", &repo, &file])? }
        }
        "8" => {
            let model = line("Model name or path: ", "Názov modelu alebo cesta: ")?;
            let layers = line(
                "Layers on the other PC (Enter to decide automatically): ",
                "Počet vrstiev na druhom PC (Enter = rozhodnúť automaticky): ",
            )?;
            if layers.is_empty() { usync(&["serve", &model])? } else { usync(&["serve", &model, "--peer-layers", &layers])? }
        }
        "9" => {
            let video = line(
                "Video or a folder with videos (drag it into this window): ",
                "Video alebo priečinok s videami (pretiahni ho do okna): ",
            )?;
            let fast = line(
                "Fastest way with the graphics chip? n = slightly better quality, much slower [Y/n] ",
                "Najrýchlejšie cez grafiku? n = trochu lepšia kvalita, oveľa pomalšie [A/n] ",
            )?;
            if fast.eq_ignore_ascii_case("n") { usync(&["video", &video, "--quality"])? } else { usync(&["video", &video])? }
        }
        "10" => {
            let on = line("Start usync with Windows? [y/n] ", "Spúšťať usync s Windowsom? [a/n] ")?;
            usync(&["autostart", if is_yes(&on) { "on" } else { "off" }])?
        }
        "11" => {
            let dir = line("Project folder (drag it into this window): ", "Priečinok projektu (pretiahni ho do okna): ")?;
            let command = line("Command: ", "Príkaz: ")?;
            let wait = line(
                "Wait for the result? n = go on in the background [Y/n] ",
                "Čakať na výsledok? n = nechať bežať na pozadí [A/n] ",
            )?;
            if wait.eq_ignore_ascii_case("n") {
                usync(&["run", "--background", "--dir", &dir, "--", &command])?
            } else {
                usync(&["run", "--dir", &dir, "--", &command])?
            }
        }
        "12" => {
            let listed = usync(&["tasks"])?;
            if !listed.success() {
                return Ok(true);
            }
            let id = line("Number of the task to fetch (Enter = none): ", "Číslo úlohy, ktorú chceš vyzdvihnúť (Enter = žiadna): ")?;
            if id.is_empty() { listed } else { usync(&["result", &id])? }
        }
        "13" => usync(&["update"])?,
        _ => return Ok(false),
    };
    Ok(true)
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

pub fn powershell(command: &str) -> Result<ExitStatus> {
    usync_core::job::command("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", command])
        // Passed as a variable, so that no path can break the quoting.
        .env("USYNC_EXE", std::env::current_exe()?)
        .status()
        .context("starting PowerShell")
}

/// False if the user declined or it failed.
pub fn elevate_firewall() -> Result<bool> {
    let status = powershell(
        "try { $p = Start-Process -FilePath $env:USYNC_EXE -ArgumentList 'firewall' -Verb RunAs -Wait -PassThru -ErrorAction Stop }
        catch { exit 1 }
        exit $p.ExitCode",
    )?;
    Ok(status.success())
}

/// Needs administrator rights.
pub fn firewall() -> Result<()> {
    let status = powershell(&format!("& {{\n{FIREWALL}\n}} -Usync $env:USYNC_EXE"))?;
    anyhow::ensure!(status.success(), "the firewall rule was not created; run this as administrator");
    Ok(())
}

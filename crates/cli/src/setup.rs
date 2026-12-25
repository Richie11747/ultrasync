//! Prepares a PC in one go, and starts the agent with Windows if wanted.
use crate::menu::ask;
use anyhow::{Context, Result};
use usync_app::tools::{self, elevate_firewall, FFMPEG, RUNTIME};
use usync_core::{lang::{is_yes, t}, Home};
use usync_jobs::program;

/// Enter means yes.
fn yes(question: &str) -> Result<bool> {
    let a = ask(&format!("{question} {} ", t("[Y/n]", "[A/n]")))?.context("no answer")?;
    Ok(a.is_empty() || is_yes(&a))
}

pub fn run(home: &Home) -> Result<()> {
    println!("{}", t(
        "Step 1 of 4: firewall. Windows will ask for administrator rights, answer Yes.",
        "Krok 1 zo 4: firewall. Windows sa opýta na práva správcu, potvrď Áno.",
    ));
    if elevate_firewall()? {
        println!("{}", t("Allowed.", "Povolené."));
    } else {
        println!("  ! {}", t(
            "Not allowed. The other PC cannot connect to this one until you repeat this step.",
            "Nepovolené. Druhý PC sa sem nepripojí, kým tento krok nezopakuješ.",
        ));
    }
    println!("\n{}", t("Step 2 of 4: Visual C++ runtime, needed for AI models.", "Krok 2 zo 4: Visual C++ runtime, treba ho pre AI modely."));
    install(RUNTIME, "Visual C++ runtime", || usync_ai::engine::check_runtime().is_ok())?;
    println!("\n{}", t("Step 3 of 4: ffmpeg, needed for videos and pictures.", "Krok 3 zo 4: ffmpeg, treba ho pre videá a fotky."));
    install(FFMPEG, "ffmpeg (100+ MB)", || program::find("ffmpeg").is_ok())?;
    println!("\n{}", t("Step 4 of 4: the role of this PC.", "Krok 4 zo 4: úloha tohto PC."));
    if yes(t(
        "Should this PC help the other one? It will start usync with Windows, not go to sleep by itself, and run ffmpeg for the other PC.",
        "Má tento PC pomáhať druhému? Spustí usync s Windowsom, sám sa neuspí a bude pre druhý PC spúšťať ffmpeg.",
    ))? {
        match program::allow(home, "ffmpeg") {
            Ok(_) => println!("{}", t("The other PC may use ffmpeg here.", "Druhý PC tu môže používať ffmpeg.")),
            Err(e) => println!("  ! {e:#}"),
        }
        autostart(true)?;
        println!("\n{}", t(
            "The other PC can also run any command here, for example builds and tests.\nAllow this only between your own PCs: it gives full control of your account here.",
            "Druhý PC tu môže spúšťať aj ľubovoľné príkazy, napríklad preklad kódu a testy.\nPovoľ to iba medzi vlastnými PC: dáva plnú kontrolu nad tvojím účtom na tomto PC.",
        ));
        let on = ask(t("Allow all commands? [y/N] ", "Povoliť všetky príkazy? [a/N] "))?.unwrap_or_default();
        let mut config = home.config()?;
        config.commands = is_yes(&on);
        home.save_config(&config)?;
        println!("{}", if config.commands {
            t("Allowed.", "Povolené.")
        } else {
            t("Not allowed. Change it with: usync commands on", "Nepovolené. Zmeníš to príkazom: usync commands on")
        });
    }
    println!("\n{}", t("Setup finished. Check of this PC:", "Nastavenie je hotové. Kontrola tohto PC:"));
    usync_app::doctor::run()
}

pub fn autostart(on: bool) -> Result<()> {
    tools::autostart(on)?;
    println!("{}", if on {
        t("This PC will be available after every sign-in.", "Tento PC bude k dispozícii po každom prihlásení.")
    } else {
        t("UltraSync no longer starts with Windows.", "UltraSync sa už nespúšťa s Windowsom.")
    });
    Ok(())
}

fn install(id: &str, name: &str, present: impl Fn() -> bool) -> Result<()> {
    if present() {
        println!("{}", t("Already installed.", "Už je nainštalované."));
        return Ok(());
    }
    if !yes(&format!("{} {name}?", t("Install with winget and accept the license of", "Nainštalovať cez winget a prijať licenciu:")))? {
        return Ok(());
    }
    if let Err(e) = tools::install(id) {
        println!("  ! {e:#}");
    }
    if !present() {
        println!("  ! {name}: {}", t("still missing, see the messages above.", "stále chýba, pozri správy vyššie."));
    }
    Ok(())
}

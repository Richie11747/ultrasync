use usync_core::lang::t;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use usync_core::sysinfo::SystemInfo;

#[derive(Deserialize)]
struct Report {
    adapters: Vec<Adapter>,
    usb4: bool,
}

#[derive(Deserialize)]
struct Adapter {
    name: String,
    description: String,
    /// Bits per second.
    speed: u64,
    wireless: bool,
    /// 0 is Public; missing when Windows has not identified the network.
    category: Option<u32>,
}

const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$adapters = @(Get-NetAdapter -Physical | Where-Object Status -eq 'Up' | ForEach-Object {
  $p = Get-NetConnectionProfile -InterfaceIndex $_.ifIndex -ErrorAction SilentlyContinue | Select-Object -First 1
  [pscustomobject]@{ name = $_.Name; description = $_.InterfaceDescription; speed = [uint64]$_.ReceiveLinkSpeed
    wireless = ($_.PhysicalMediaType -match '802.11'); category = $(if ($p) { [int]$p.NetworkCategory } else { $null }) } })
$usb4 = [bool](Get-PnpDevice -PresentOnly | Where-Object { $_.FriendlyName -match 'USB4.*Host Router' })
ConvertTo-Json -Compress -Depth 4 @{ adapters = $adapters; usb4 = $usb4 }
"#;

pub fn run() -> Result<()> {
    let s = SystemInfo::collect();
    println!("{}, {} threads", s.cpu, s.threads);
    println!(
        "RAM {:.1} GB free of {:.1} GB, CPU load {:.0} %",
        s.ram_available as f64 / 1e9,
        s.ram_total as f64 / 1e9,
        s.cpu_load
    );
    if s.cpu_load > 30.0 {
        println!("  ! {}", t("Other programs are using the CPU, benchmarks will be too low now.", "Procesor zaťažujú iné programy, merania teraz vyjdú horšie."));
    }
    if let Err(e) = usync_ai::engine::check_runtime() {
        println!("  ! {e}");
    }
    let out = usync_core::job::command("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .output()
        .context("starting PowerShell")?;
    ensure!(out.status.success(), "reading network settings: {}", String::from_utf8_lossy(&out.stderr));
    let report: Report = serde_json::from_slice(&out.stdout).context("unexpected PowerShell output")?;
    if report.adapters.is_empty() {
        println!("  ! {}", t("No active network connection.", "Žiadne aktívne pripojenie k sieti."));
    }
    for a in &report.adapters {
        println!("{} ({}): {} Mbit/s", a.name, a.description, a.speed / 1_000_000);
        for p in problems(a) {
            println!("  ! {p}");
        }
    }
    println!("USB4: {}", if report.usb4 { "yes" } else { "no" });
    Ok(())
}

fn problems(a: &Adapter) -> Vec<&'static str> {
    let mut v = vec![];
    if a.wireless {
        v.push(t("Wi-Fi has uneven latency. Use a network cable for AI models.", "Wi-Fi má kolísavú odozvu. Pre AI modely použi kábel."));
    } else if a.speed < 1_000_000_000 {
        v.push(t(
            "Slower than 1 Gbit/s. Try a Cat5e or better cable, another port, or a direct cable between the PCs.",
            "Pomalšie než 1 Gbit/s. Skús kábel Cat5e alebo lepší, iný port alebo priamy kábel medzi PC.",
        ));
    }
    if a.category == Some(0) {
        v.push(t(
            "Public network: Windows blocks incoming connections until usync is allowed in the firewall (menu 1).",
            "Verejná sieť: Windows blokuje prichádzajúce spojenia, kým usync nepovolíš vo firewalle (voľba 1).",
        ));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_public_cable_has_two_problems() {
        let mut a = Adapter { name: "e".into(), description: "".into(), speed: 100_000_000, wireless: false, category: Some(0) };
        assert_eq!(problems(&a).len(), 2);
        a.speed = 1_000_000_000;
        a.category = Some(1);
        assert!(problems(&a).is_empty());
    }
}

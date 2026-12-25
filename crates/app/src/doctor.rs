use usync_core::lang::t;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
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

/// Result of the checks, for the window and the command line.
#[derive(Serialize)]
pub struct Checks {
    pub lines: Vec<String>,
    pub problems: Vec<String>,
}

/// Takes a few seconds. Blocking.
pub fn check() -> Result<Checks> {
    let s = SystemInfo::collect();
    let mut lines = vec![
        format!("{}, {} threads", s.cpu, s.threads),
        format!("RAM {:.1} / {:.1} GB, CPU {:.0} %", s.ram_available as f64 / 1e9, s.ram_total as f64 / 1e9, s.cpu_load),
    ];
    let mut problems: Vec<String> = vec![];
    if s.cpu_load > 30.0 {
        problems.push(t("Other programs are using the CPU, benchmarks will be too low now.", "Procesor zaťažujú iné programy, merania teraz vyjdú horšie.").into());
    }
    if let Err(e) = usync_ai::engine::check_runtime() {
        problems.push(e.to_string());
    }
    let out = usync_core::job::command("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .output()
        .context("starting PowerShell")?;
    ensure!(out.status.success(), "reading network settings: {}", String::from_utf8_lossy(&out.stderr));
    let report: Report = serde_json::from_slice(&out.stdout).context("unexpected PowerShell output")?;
    if report.adapters.is_empty() {
        problems.push(t("No active network connection.", "Žiadne aktívne pripojenie k sieti.").into());
    }
    for a in &report.adapters {
        lines.push(format!("{} ({}): {} Mbit/s", a.name, a.description, a.speed / 1_000_000));
        problems.extend(self::problems(a).into_iter().map(String::from));
    }
    lines.push(format!("USB4: {}", if report.usb4 { t("yes", "áno") } else { t("no", "nie") }));
    Ok(Checks { lines, problems })
}

pub fn run() -> Result<()> {
    let c = check()?;
    c.lines.iter().for_each(|l| println!("{l}"));
    c.problems.iter().for_each(|p| println!("  ! {p}"));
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
            "Public network: Windows blocks incoming connections until UltraSync is allowed in the firewall.",
            "Verejná sieť: Windows blokuje prichádzajúce spojenia, kým UltraSync nepovolíš vo firewalle.",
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

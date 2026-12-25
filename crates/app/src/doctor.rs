use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use usync_agent::firewall;
use usync_core::lang::t;

#[derive(Deserialize)]
struct Report {
    adapters: Vec<Adapter>,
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
ConvertTo-Json -Compress -Depth 4 @{ adapters = $adapters }
"#;

/// Looks for what slows down or blocks the connection.
#[derive(Serialize)]
pub struct Checks {
    pub lines: Vec<String>,
    pub problems: Vec<String>,
}

/// Takes a few seconds. Blocking.
pub fn check() -> Result<Checks> {
    let (mut lines, mut problems) = (vec![], vec![]);
    let out = usync_core::job::command("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .output()
        .context("starting PowerShell")?;
    ensure!(out.status.success(), "reading network settings: {}", String::from_utf8_lossy(&out.stderr));
    let report: Report = serde_json::from_slice(&out.stdout).context("unexpected PowerShell output")?;
    if report.adapters.is_empty() {
        problems.push(t("No active network connection.", "Žiadne aktívne pripojenie k sieti.").to_string());
    }
    for a in &report.adapters {
        lines.push(format!("{} ({}): {} Mbit/s", a.name, a.description, a.speed / 1_000_000));
        problems.extend(self::problems(a, firewall::allowed()).into_iter().map(String::from));
    }
    Ok(Checks { lines, problems })
}

fn problems(a: &Adapter, allowed: bool) -> Vec<&'static str> {
    let mut v = vec![];
    if a.wireless {
        v.push(t("This PC is on Wi-Fi. A network cable is usually faster and steadier.", "Tento PC je na Wi-Fi. Kábel býva rýchlejší a stabilnejší."));
    } else if a.speed < 1_000_000_000 {
        v.push(t(
            "Slower than 1 Gbit/s. Try a Cat5e or better cable, another port, or a direct cable between the PCs.",
            "Pomalšie než 1 Gbit/s. Skús kábel Cat5e alebo lepší, iný port alebo priamy kábel medzi PC.",
        ));
    }
    if a.category == Some(0) && !allowed {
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
        assert_eq!(problems(&a, false).len(), 2);
        assert_eq!(problems(&a, true).len(), 1);
        a.speed = 1_000_000_000;
        a.category = Some(1);
        assert!(problems(&a, false).is_empty());
    }
}

//! Whether Windows Firewall lets other PCs connect to this program. Reading
//! the rules needs no administrator rights.
use std::{path::Path, ptr::null_mut};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumValueW, RegOpenKeyExW, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};

const RULES: &str = "SYSTEM\\CurrentControlSet\\Services\\SharedAccess\\Parameters\\FirewallPolicy\\FirewallRules";

fn rules() -> Vec<String> {
    let key: Vec<u16> = RULES.encode_utf16().chain([0]).collect();
    let mut out = vec![];
    // SAFETY: the buffers have the sizes that we pass, and the key is closed.
    unsafe {
        let mut h = null_mut();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, key.as_ptr(), 0, KEY_READ, &mut h) != 0 {
            return out;
        }
        let mut name = vec![0u16; 16_384];
        let mut data = vec![0u16; 32_768];
        for i in 0.. {
            let (mut n, mut bytes, mut kind) = (name.len() as u32, data.len() as u32 * 2, 0);
            let r = RegEnumValueW(h, i, name.as_mut_ptr(), &mut n, null_mut(), &mut kind, data.as_mut_ptr().cast(), &mut bytes);
            const MORE_DATA: u32 = 234;
            match r {
                0 if kind == REG_SZ => out.push(String::from_utf16_lossy(&data[..bytes as usize / 2]).trim_end_matches('\0').into()),
                0 | MORE_DATA => {}
                _ => break,
            }
        }
        RegCloseKey(h);
    }
    out
}

/// Whether incoming connections to this program are allowed.
pub fn allowed() -> bool {
    std::env::current_exe().is_ok_and(|exe| allowed_by(&rules(), &exe))
}

fn allowed_by(rules: &[String], exe: &Path) -> bool {
    let app = format!("|app={}|", exe.to_string_lossy().to_lowercase());
    let of = |action: &str, r: &String| {
        let r = format!("{}|", r.to_lowercase());
        r.contains(&app) && r.contains("|active=true|") && r.contains("|dir=in|") && r.contains(action)
    };
    rules.iter().any(|r| of("|action=allow|", r) && r.contains("Protocol=6|")) && !rules.iter().any(|r| of("|action=block|", r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocking_rule_wins() {
        let r = |action: &str, active: &str| {
            format!("v2.33|Action={action}|Active={active}|Dir=In|Protocol=6|LPort=47800|RA4=LocalSubnet|App=C:\\usync\\UltraSync.exe|Name=usync|")
        };
        let exe = Path::new("c:\\USYNC\\ultrasync.exe");
        assert!(allowed_by(&[r("Allow", "TRUE")], exe));
        assert!(!allowed_by(&[r("Allow", "FALSE")], exe));
        assert!(!allowed_by(&[r("Allow", "TRUE"), r("Block", "TRUE")], exe));
        assert!(!allowed_by(&[r("Allow", "TRUE")], Path::new("C:\\x.exe")));
    }

    #[test]
    fn windows_has_rules() {
        assert!(rules().iter().any(|r| r.contains("|Action=Allow|")));
    }
}

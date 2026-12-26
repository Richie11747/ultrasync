//! Small secrets on the disk, encrypted by Windows for this account.
use anyhow::{ensure, Context, Result};
use std::{fs, path::Path, ptr::{null, null_mut}};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
};

fn convert(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // SAFETY: the input is only read, and the output is copied and freed.
    unsafe {
        let ok = if protect {
            CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        ensure!(ok != 0, "Windows cannot {} this: {}", if protect { "encrypt" } else { "decrypt" }, std::io::Error::last_os_error());
        let copy = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(copy)
    }
}

/// Saves a secret, or removes it if it is empty.
pub fn save(path: &Path, secret: &str) -> Result<()> {
    if secret.is_empty() {
        return match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    fs::write(path, convert(secret.as_bytes(), true)?).with_context(|| format!("writing {}", path.display()))
}

pub fn load(path: &Path) -> Result<Option<String>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(String::from_utf8(convert(&b, false)?)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_unreadable_on_the_disk() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.bin");
        assert_eq!(load(&p).unwrap(), None);
        save(&p, "sk-ant-oat01-žltý").unwrap();
        assert_eq!(load(&p).unwrap().unwrap(), "sk-ant-oat01-žltý");
        assert!(!fs::read(&p).unwrap().windows(6).any(|w| w == b"sk-ant"));
        save(&p, "").unwrap();
        assert!(!p.exists());
        save(&p, "").unwrap();
    }
}

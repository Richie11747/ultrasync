//! Paths that come from the other PC, and well-known folders of this one.
use anyhow::{bail, ensure, Result};
use std::{
    fs,
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Component, Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::{
    core::GUID,
    Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{
            FOLDERID_Downloads, FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_SendTo, FOLDERID_Startup, FOLDERID_Windows,
            SHGetKnownFolderPath,
        },
    },
};

const REPARSE_POINT: u32 = 0x400;

/// Turns a path sent by the other PC into one inside `root`, or refuses it.
pub fn inside(root: &Path, name: &str) -> Result<PathBuf> {
    let rel = Path::new(name);
    let plain = rel.components().all(|c| match c {
        Component::Normal(n) => {
            let n = n.to_string_lossy();
            !n.contains(':') && !n.ends_with(['.', ' ']) && !n.eq_ignore_ascii_case(".git")
        }
        _ => false,
    });
    ensure!(plain && !name.is_empty(), "refusing the path {name:?}");
    // A link inside the folder must not lead out of it.
    let mut dir = root.join(rel);
    while dir.pop() && dir != root {
        if let Ok(m) = fs::symlink_metadata(&dir) {
            if m.file_attributes() & REPARSE_POINT != 0 && m.file_type().is_symlink() {
                bail!("refusing {name:?}, a folder in it is a link");
            }
        }
    }
    Ok(root.join(rel))
}

fn known(id: &GUID) -> Option<PathBuf> {
    let mut p = null_mut();
    // SAFETY: on success Windows returns a string that ends with zero, which we
    // copy and free; it must be freed after a failure too.
    unsafe {
        let ok = SHGetKnownFolderPath(id, 0, null_mut(), &mut p) == 0;
        let path = ok.then(|| {
            let len = (0..).take_while(|&i| *p.add(i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, len)))
        });
        CoTaskMemFree(p.cast());
        path
    }
}

pub fn downloads() -> Option<PathBuf> {
    known(&FOLDERID_Downloads)
}

pub fn profile() -> Option<PathBuf> {
    known(&FOLDERID_Profile)
}

pub fn startup() -> Option<PathBuf> {
    known(&FOLDERID_Startup)
}

// Asked from Windows, because anyone can change the variables of their own programs.
pub fn program_files() -> Option<PathBuf> {
    known(&FOLDERID_ProgramFiles)
}

pub fn program_data() -> Option<PathBuf> {
    known(&FOLDERID_ProgramData)
}

pub fn windows() -> Option<PathBuf> {
    known(&FOLDERID_Windows)
}

/// What Explorer offers under "Send to".
pub fn send_to() -> Option<PathBuf> {
    known(&FOLDERID_SendTo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_leave_the_folder() {
        let root = Path::new("C:\\p");
        for bad in ["", "../x", "a/../../x", "/x", "C:/x", "C:x", "\\\\srv\\s\\x", "a:stream", ".git/hooks/pre-commit", "a/.GIT/config", ".git./x", "x "] {
            assert!(inside(root, bad).is_err(), "{bad}");
        }
        assert_eq!(inside(root, "a/b.txt").unwrap(), Path::new("C:\\p\\a\\b.txt"));
        assert!(inside(root, ".gitignore").is_ok());
    }

    #[test]
    fn known_folders_exist() {
        for p in [downloads(), profile(), startup(), send_to(), program_files(), program_data(), windows()] {
            assert!(p.unwrap().is_absolute());
        }
    }
}

//! Program files of ours that go by another name.
use anyhow::{Context, Result};
use std::{fs, path::Path};

/// Windows treats a program with a window differently from one for a terminal.
/// Both of ours are the same except for that mark, so one can become the other.
pub fn for_terminal(mut exe: Vec<u8>) -> Option<Vec<u8>> {
    const CONSOLE: u16 = 3;
    let at = u32::from_le_bytes(exe.get(0x3c..0x40)?.try_into().ok()?) as usize;
    if exe.get(at..at + 4)? != b"PE\0\0" {
        return None;
    }
    // After the signature and the first header, 68 bytes into the second one.
    let subsystem = at + 4 + 20 + 68;
    exe.get_mut(subsystem..subsystem + 2)?.copy_from_slice(&CONSOLE.to_le_bytes());
    Some(exe)
}

/// Makes room for a file. A program that runs cannot be removed, only renamed.
pub fn clear(path: &Path) -> Result<()> {
    if !path.exists() || fs::remove_file(path).is_ok() {
        return Ok(());
    }
    let away = path.with_extension(format!("{}.old", crate::clock::now_ms()));
    fs::rename(path, away).with_context(|| format!("replacing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_with_a_window_becomes_one_for_a_terminal() {
        let me = fs::read(std::env::current_exe().unwrap()).unwrap();
        let at = u32::from_le_bytes(me[0x3c..0x40].try_into().unwrap()) as usize + 92;
        let mut window = me.clone();
        window[at] = 2;
        // Tests belong to a terminal already, so this must give the very same.
        assert!(for_terminal(window).unwrap() == me);
        assert!(for_terminal(vec![0; 100]).is_none() && for_terminal(vec![]).is_none());
    }
}

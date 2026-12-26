//! Messages of programs that have no console.
use anyhow::Result;
use std::path::Path;

/// From now on, everything that is printed goes to a file in this folder.
pub fn to_file(dir: &Path, name: &str) -> Result<()> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    std::fs::create_dir_all(dir)?;
    let file = dir.join(format!("{name}.log"));
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::rename(&file, dir.join(format!("{name}.old.log")));
    }
    let f = std::fs::File::options().create(true).append(true).open(file)?;
    let h = f.into_raw_handle();
    // SAFETY: the handle stays open until the program ends.
    unsafe {
        SetStdHandle(STD_OUTPUT_HANDLE, h);
        SetStdHandle(STD_ERROR_HANDLE, h);
    }
    Ok(())
}

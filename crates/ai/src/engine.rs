//! A pinned llama.cpp build. Its RPC protocol changes between builds, so both
//! PCs must use exactly this one.
use crate::download::{system32, verified};
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::Mutex,
};
use usync_core::Home;

pub const BUILD: &str = "b13685";
const SHA256: &str = "d8545d76f1a1fd14005ea7b368d3ff04a48c6d7bbbf50f27487a6bb252f3f8ba";

/// llama.cpp's Windows build needs these and does not include them.
pub fn check_runtime() -> Result<()> {
    let found = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"].iter().all(|f| system32(f).exists());
    ensure!(
        found,
        "the Visual C++ runtime is missing, AI models need it. Install it from https://aka.ms/vs/17/release/vc_redist.x64.exe"
    );
    Ok(())
}

static INSTALL: Mutex<()> = Mutex::new(());

/// Returns the engine's directory, installing it on first use. Blocking.
pub fn ensure(home: &Home) -> Result<PathBuf> {
    check_runtime()?;
    let _one_at_a_time = INSTALL.lock().unwrap_or_else(|e| e.into_inner());
    let base = home.path().join("engine");
    let dir = base.join(BUILD);
    if dir.exists() {
        return Ok(dir);
    }
    println!("Installing llama.cpp {BUILD}...");
    fs::create_dir_all(&base)?;
    let zip = base.join(format!("{BUILD}.zip"));
    let url = format!("https://github.com/ggml-org/llama.cpp/releases/download/{BUILD}/llama-{BUILD}-bin-win-cpu-x64.zip");
    verified(&url, &zip, SHA256)?;
    let tmp = base.join(format!("{BUILD}.tmp"));
    if tmp.exists() {
        fs::remove_dir_all(&tmp)?;
    }
    fs::create_dir(&tmp)?;
    // The tar.exe in Windows also reads zip files.
    let ok = Command::new(system32("tar.exe"))
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(&tmp)
        .status()
        .context("starting tar")?
        .success();
    ensure!(ok, "unpacking the engine failed");
    fs::rename(&tmp, &dir)?;
    let _ = fs::remove_file(&zip);
    Ok(dir)
}

use crate::download;
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{fs, path::{Path, PathBuf}};
use usync_core::Home;

#[derive(Deserialize)]
struct Entry {
    path: String,
    size: u64,
    lfs: Option<Lfs>,
}

#[derive(Deserialize)]
struct Lfs {
    /// SHA-256 of the file.
    oid: String,
}

fn safe(s: &str) -> bool {
    !s.contains("..") && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c))
}

/// GGUF files in a repository, with their size. Blocking.
pub fn list(repo: &str) -> Result<Vec<(String, u64)>> {
    Ok(entries(repo)?.into_iter().map(|e| (e.path, e.size)).collect())
}

fn entries(repo: &str) -> Result<Vec<Entry>> {
    ensure!(safe(repo) && repo.split('/').count() == 2, "expected a repository like Qwen/Qwen3-30B-A3B-GGUF");
    let list = download::get_text(&format!("https://huggingface.co/api/models/{repo}/tree/main?recursive=true"))
        .context("reading the repository (does it exist, and is it public?)")?;
    let mut entries: Vec<Entry> = serde_json::from_str(&list)?;
    entries.retain(|e| e.path.ends_with(".gguf"));
    Ok(entries)
}

/// Downloads a GGUF file from Hugging Face and checks its hash. Blocking.
pub fn pull(home: &Home, repo: &str, file: Option<&str>) -> Result<PathBuf> {
    let entries = entries(repo)?;
    let Some(entry) = file.and_then(|f| entries.iter().find(|e| e.path == f)) else {
        let names: Vec<_> = entries.iter().map(|e| format!("  {}  {:.1} GB", e.path, e.size as f64 / 1e9)).collect();
        bail!("choose one of these files:\n{}", names.join("\n"));
    };
    ensure!(safe(&entry.path), "unexpected file name {}", entry.path);
    let sha = &entry.lfs.as_ref().context("the repository gives no hash for this file")?.oid;
    let dir = home.path().join("models");
    fs::create_dir_all(&dir)?;
    let target = dir.join(Path::new(&entry.path).file_name().context("no file name")?);
    if target.exists() && target.metadata()?.len() == entry.size {
        return Ok(target);
    }
    download::verified(&format!("https://huggingface.co/{repo}/resolve/main/{}", entry.path), &target, sha)?;
    Ok(target)
}

/// Accepts a path, or the name of a downloaded model.
pub fn find(home: &Home, name: &str) -> Result<PathBuf> {
    let models = home.path().join("models");
    [PathBuf::from(name), models.join(name), models.join(format!("{name}.gguf"))]
        .into_iter()
        .find(|p| p.is_file())
        .with_context(|| format!("no model {name}; download one with `usync pull`"))
}

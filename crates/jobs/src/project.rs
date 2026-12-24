//! The files of a project, and copying them between the PCs safely.
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

/// Never copied: large, and rebuilt by the tools on each PC. They stay in place
/// on the other PC, so its next build is quick.
const SKIP: [&str; 8] = [".git", "target", "node_modules", ".venv", "venv", "__pycache__", ".next", ".gradle"];
const MAX_BYTES: u64 = 2_000_000_000;
const MAX_FILES: usize = 100_000;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub size: u64,
    pub hash: String,
}

/// Relative path with forward slashes, and content.
pub type Files = BTreeMap<String, Entry>;

/// Time of the last change of each file, in nanoseconds since 1970.
pub type Stamps = BTreeMap<String, u64>;

fn stamp(m: &fs::Metadata) -> u64 {
    let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    t.map_or(0, |d| d.as_nanos() as u64)
}

pub fn stamps(root: &Path, files: &Files) -> Stamps {
    let of = |n: &String| fs::metadata(root.join(n)).ok().map(|m| (n.clone(), stamp(&m)));
    files.keys().filter_map(of).collect()
}

/// Lists all files except those in `.gitignore` and [`SKIP`].
pub fn scan(root: &Path) -> Result<Files> {
    scan_after(root, &Files::new(), &Stamps::new())
}

/// Like [`scan`], but trusts that files with the same size and time as before
/// are unchanged. Reading new files is slow, because virus scanners check each.
pub fn scan_after(root: &Path, before: &Files, stamps: &Stamps) -> Result<Files> {
    let walk = ignore::WalkBuilder::new(root)
        .hidden(false)
        .ignore(false)
        .parents(false)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .filter_entry(|e| e.depth() == 0 || !SKIP.iter().any(|s| e.file_name().eq_ignore_ascii_case(s)))
        .build();
    let mut paths = vec![];
    let mut total = 0;
    for e in walk {
        let e = e?;
        if !e.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let m = e.metadata()?;
        total += m.len();
        paths.push((e.into_path(), m.len(), stamp(&m)));
        ensure!(
            total <= MAX_BYTES && paths.len() <= MAX_FILES,
            "{} has more than 2 GB or 100,000 files; start this in the project's folder, or list large files in .gitignore",
            root.display()
        );
    }
    let mut files = Files::new();
    for (p, size, time) in paths {
        let Some(name) = p.strip_prefix(root)?.to_str().map(|s| s.replace('\\', "/")) else {
            eprintln!("skipping {}, its name is not valid text", p.display());
            continue;
        };
        let same = before.get(&name).filter(|b| b.size == size && stamps.get(&name) == Some(&time));
        let entry = match same {
            Some(b) => b.clone(),
            None => entry(&p)?,
        };
        files.insert(name, entry);
    }
    Ok(files)
}

pub fn entry(path: &Path) -> Result<Entry> {
    let read = || -> std::io::Result<Entry> {
        let mut f = fs::File::open(path)?;
        let mut h = blake3::Hasher::new();
        let size = std::io::copy(&mut f, &mut h)?;
        Ok(Entry { size, hash: h.finalize().to_hex().to_string() })
    };
    read().with_context(|| format!("reading {}", path.display()))
}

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
    // A link inside the project must not lead out of it.
    let mut dir = root.join(rel);
    while dir.pop() && dir != root {
        if let Ok(m) = fs::symlink_metadata(&dir) {
            use std::os::windows::fs::MetadataExt;
            const REPARSE_POINT: u32 = 0x400;
            if m.file_attributes() & REPARSE_POINT != 0 {
                bail!("refusing {name:?}, a folder in it is a link");
            }
        }
    }
    Ok(root.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_leave_the_project() {
        let root = Path::new("C:\\p");
        for bad in ["", "../x", "a/../../x", "/x", "C:/x", "C:x", "\\\\srv\\s\\x", "a:stream", ".git/hooks/pre-commit", "a/.GIT/config", ".git./x", "x "] {
            assert!(inside(root, bad).is_err(), "{bad}");
        }
        assert_eq!(inside(root, "a/b.txt").unwrap(), Path::new("C:\\p\\a\\b.txt"));
        assert!(inside(root, ".gitignore").is_ok());
    }

    #[test]
    fn scan_leaves_out_ignored_files() {
        let d = tempfile::tempdir().unwrap();
        let w = |p: &str, s: &str| {
            let p = d.path().join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, s).unwrap();
        };
        w(".gitignore", "*.log\n");
        w("a.log", "x");
        w("src/a.rs", "x");
        w("node_modules/m/i.js", "x");
        w(".git/config", "x");
        assert_eq!(scan(d.path()).unwrap().into_keys().collect::<Vec<_>>(), [".gitignore", "src/a.rs"]);
    }
}

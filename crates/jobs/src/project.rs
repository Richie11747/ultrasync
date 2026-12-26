//! The files of a project.
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
pub use usync_core::paths::inside;

/// Never copied: large, and rebuilt by the tools on each PC. They stay in place
/// on the other PC, so its next build is quick.
const SKIP: [&str; 9] = [".git", ".ultrasync", "target", "node_modules", ".venv", "venv", "__pycache__", ".next", ".gradle"];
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

pub(crate) fn stamp(m: &fs::Metadata) -> u64 {
    let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    t.map_or(0, |d| d.as_nanos() as u64)
}

pub fn stamps(root: &Path, files: &Files) -> Stamps {
    let of = |n: &String| fs::metadata(root.join(n)).ok().map(|m| (n.clone(), stamp(&m)));
    files.keys().filter_map(of).collect()
}

/// Lists all files except those in `.gitignore` and [`SKIP`]. Trusts that files
/// with the same size and time as before are unchanged: reading new files is slow,
/// because virus scanners check each.
pub fn scan_after(root: &Path, before: &Files, stamps: &Stamps) -> Result<Files> {
    Ok(read(root, walk(root)?, before, stamps)?.0)
}

/// The same for the PC where people work, with the times for the next look. It
/// also finds what [`generated`] tells.
pub fn look(root: &Path, before: &Files, stamps: &Stamps) -> Result<(Files, Stamps)> {
    let mut found = walk(root)?;
    let known: std::collections::HashSet<PathBuf> = found.iter().map(|f| f.0.clone()).collect();
    found.extend(generated(root).into_iter().filter(|f| !known.contains(&f.0)));
    read(root, found, before, stamps)
}

/// A file with its size and the time of its last change.
type Found = (PathBuf, u64, u64);

/// Descriptions of types that tools such as Next.js write into hidden folders.
/// They are ignored by Git, but without them a check there says something else.
fn generated(root: &Path) -> Vec<Found> {
    const MAX: usize = 2000;
    let inside = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let describes = |p: &Path| name(p).ends_with(".d.ts") || name(p).starts_with("tsconfig") && name(p).ends_with(".json");
    let mut files: Vec<PathBuf> = inside(root).into_iter().filter(|p| name(p).ends_with(".d.ts")).collect();
    let mut folders = vec![];
    for hidden in inside(root).into_iter().filter(|p| name(p).starts_with('.') && ![".git", ".ultrasync", ".venv", ".gradle"].contains(&name(p).as_str())) {
        for p in inside(&hidden) {
            if describes(&p) {
                files.push(p);
            } else if name(&p) == "types" {
                folders.push(p);
            } else {
                folders.push(p.join("types"));
            }
        }
    }
    while let (Some(dir), true) = (folders.pop(), files.len() <= MAX) {
        for p in inside(&dir) {
            if p.is_dir() { folders.push(p) } else { files.push(p) }
        }
    }
    let with_stamp = |p: PathBuf| fs::metadata(&p).ok().filter(|m| m.is_file()).map(|m| (p, m.len(), stamp(&m)));
    // So many do not describe types.
    if files.len() > MAX { vec![] } else { files.into_iter().filter_map(with_stamp).collect() }
}

fn walk(root: &Path) -> Result<Vec<Found>> {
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
    Ok(paths)
}

fn read(root: &Path, found: Vec<Found>, before: &Files, stamps: &Stamps) -> Result<(Files, Stamps)> {
    let (mut files, mut times) = (Files::new(), Stamps::new());
    for (p, size, time) in found {
        let Some(name) = p.strip_prefix(root)?.to_str().map(|s| s.replace('\\', "/")) else {
            eprintln!("skipping {}, its name is not valid text", p.display());
            continue;
        };
        let same = before.get(&name).filter(|b| b.size == size && stamps.get(&name) == Some(&time));
        let entry = match same {
            Some(b) => b.clone(),
            None => entry(&p)?,
        };
        // Taken before reading, so a change in the meantime shows the next time.
        times.insert(name.clone(), time);
        files.insert(name, entry);
    }
    Ok((files, times))
}

/// Whether a file probably holds passwords or keys, by its name. Such files do
/// not leave this PC unless the user allows it for the project.
pub fn secret(path: &str) -> bool {
    const NAMES: [&str; 12] = [
        ".envrc", ".netrc", "_netrc", ".pgpass", ".git-credentials", "credentials.json", "secrets.json", "secrets.yml", "secrets.yaml",
        "secrets.toml", ".credentials.json", "client_secret.json",
    ];
    const ENDINGS: [&str; 9] = [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".ppk", ".tfstate", ".tfvars"];
    /// Shown to others on purpose.
    const EXAMPLES: [&str; 5] = ["example", "sample", "template", "dist", "defaults"];
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let env = name == ".env" || name.strip_prefix(".env.").is_some_and(|rest| !EXAMPLES.iter().any(|e| rest.split('.').any(|part| part == *e)));
    let ssh = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].contains(&name.as_str());
    env || ssh || NAMES.contains(&name.as_str()) || ENDINGS.iter().any(|e| name.ends_with(e))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_known_by_name() {
        for yes in [".env", "a/b/.env.local", ".ENV.Production", "x/server.pem", "id_ed25519", "deploy/id_rsa", "secrets.yaml"] {
            assert!(secret(yes), "{yes}");
        }
        for no in [".env.example", ".env.local.example", "src/env.ts", "id_rsa.pub", "keys.md", "monkey", ".environment"] {
            assert!(!secret(no), "{no}");
        }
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
        w(".ultrasync/versions/old.rs", "x");
        let scan = || scan_after(d.path(), &Files::new(), &Stamps::new()).unwrap();
        assert_eq!(scan().into_keys().collect::<Vec<_>>(), [".gitignore", "src/a.rs"]);
        // Types that were made from the project belong to it.
        w(".gitignore", "*.log\nnext-env.d.ts\n");
        for made in ["next-env.d.ts", ".next/types/app/page.ts", ".next/dev/types/routes.d.ts", ".svelte-kit/tsconfig.json"] {
            w(made, "x");
        }
        w(".next/cache/big.pack", "x");
        w(".next/server/app/page.js", "x");
        let (files, stamps) = look(d.path(), &Files::new(), &Stamps::new()).unwrap();
        let expected = [".gitignore", ".next/dev/types/routes.d.ts", ".next/types/app/page.ts", ".svelte-kit/tsconfig.json", "next-env.d.ts", "src/a.rs"];
        assert_eq!(files.keys().collect::<Vec<_>>(), expected);
        // The second look notices what has changed.
        assert_eq!(look(d.path(), &files, &stamps).unwrap(), (files.clone(), stamps.clone()));
        w("src/a.rs", "longer");
        assert_ne!(look(d.path(), &files, &stamps).unwrap().0, files);
    }
}

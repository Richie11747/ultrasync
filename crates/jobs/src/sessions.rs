//! Recent sessions of Claude Code on this PC, to choose from. The format of
//! their files is not documented, so whatever is missing is left out.
use crate::claude;
use serde::Serialize;
use serde_json::Value;
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// The end of a file that is read. Names and the last request are near it.
const TAIL: u64 = 512 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct Session {
    pub id: String,
    pub file: PathBuf,
    /// Folder of the project.
    pub dir: PathBuf,
    pub title: String,
    /// Milliseconds since 1970.
    pub changed: u64,
}

/// The newest `count` sessions that people had in projects that still exist.
pub fn recent(count: usize) -> Vec<Session> {
    claude::home().map(|h| recent_in(&h, count)).unwrap_or_default()
}

fn recent_in(home: &Path, count: usize) -> Vec<Session> {
    let folders = fs::read_dir(home.join("projects")).into_iter().flatten().flatten();
    let files = folders.flat_map(|p| fs::read_dir(p.path()).into_iter().flatten().flatten().map(|f| f.path()));
    let mut files: Vec<(u64, PathBuf)> = files
        .filter(|f| f.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|f| {
            let time = fs::metadata(&f).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
            Some((time.as_millis() as u64, f))
        })
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    files.into_iter().filter_map(|(changed, f)| read(&f, changed, true)).take(count).collect()
}

/// One session by its number, also one that a program had.
pub fn by_id(id: &str) -> Option<Session> {
    let plain = id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    read(&claude::session_file(&claude::home()?, id).filter(|_| plain)?, 0, false)
}

fn read(file: &Path, changed: u64, only_people: bool) -> Option<Session> {
    let mut f = fs::File::open(file).ok()?;
    let size = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(size.saturating_sub(TAIL))).ok()?;
    let mut data = vec![];
    f.read_to_end(&mut data).ok()?;
    let (mut dir, mut title, mut request, mut by_people) = (None, None, None, false);
    for line in data.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
        dir = v["cwd"].as_str().map(PathBuf::from).or(dir);
        // Programs that use Claude Code say so here.
        by_people |= v["entrypoint"].as_str().is_some_and(|e| !e.starts_with("sdk"));
        let kind = v["type"].as_str().unwrap_or_default();
        if kind.ends_with("title") || kind == "summary" || kind == "agent-name" {
            let of = |k: &str| v[k].as_str().map(String::from);
            title = of("customTitle").or_else(|| of("aiTitle")).or_else(|| of("title")).or_else(|| of("agentName")).or_else(|| of("summary")).or(title);
        }
        if kind == "last-prompt" {
            request = v["lastPrompt"].as_str().map(String::from).or(request);
        }
    }
    let dir = dir.filter(|d| (by_people || !only_people) && d.is_dir())?;
    let title = title.or(request).unwrap_or_else(|| "Claude Code".into()).split_whitespace().collect::<Vec<_>>().join(" ");
    let title = if title.chars().count() > 90 { title.chars().take(90).chain(['…']).collect() } else { title };
    Some(Session { id: file.file_stem()?.to_string_lossy().into(), file: file.into(), dir, title, changed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sessions_of_people_with_a_name_are_offered() {
        let d = tempfile::tempdir().unwrap();
        let project = d.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let folder = d.path().join("projects/x");
        fs::create_dir_all(&folder).unwrap();
        let write = |id: &str, lines: &[Value]| fs::write(folder.join(format!("{id}.jsonl")), lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        let said = |e: &str, dir: &Path| json!({ "type": "user", "cwd": dir, "entrypoint": e });
        write("a", &[said("cli", &project), json!({ "type": "last-prompt", "lastPrompt": "do\n this" })]);
        write("b", &[said("cli", &project), json!({ "type": "ai-title", "aiTitle": "Named" }), json!({ "type": "last-prompt", "lastPrompt": "x" })]);
        write("program", &[said("sdk-cli", &project), json!({ "type": "last-prompt", "lastPrompt": "x" })]);
        write("gone", &[said("cli", &d.path().join("gone")), json!({ "type": "last-prompt", "lastPrompt": "x" })]);
        fs::write(folder.join("broken.jsonl"), "{").unwrap();
        let mut found = recent_in(d.path(), 10);
        found.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(found.iter().map(|s| (s.id.as_str(), s.title.as_str())).collect::<Vec<_>>(), [("a", "do this"), ("b", "Named")]);
        assert_eq!(recent_in(d.path(), 1).len(), 1);
        // By its number, every session can be chosen.
        assert!(read(&folder.join("program.jsonl"), 0, false).is_some());
        assert!(read(&folder.join("gone.jsonl"), 0, false).is_none());
    }
}

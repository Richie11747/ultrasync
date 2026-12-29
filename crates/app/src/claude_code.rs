//! Connects Claude Code on this PC with the other one. Its checks then go through
//! our stand-ins for npm, and it knows how to hand work over. All of it is in
//! files that people can read, and one switch takes it back.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
use usync_core::Home;
use usync_jobs::claude;

/// Programs that are replaced by this one, see `stand_in.rs` of the command line.
pub const STAND_INS: [&str; 2] = ["npm", "npx"];
/// Marks a folder with stand-ins, so that none of them takes another for real.
pub const STAND_INS_NOTE: &str = "stand-ins.txt";
const NOTE: &str = "UltraSync put these programs here for Claude Code. npm.exe and npx.exe start the real
npm and npx. Only a check such as \"tsc --noEmit\" or tests may come from your other PC,
which has done it ahead or does a part of it. Turn it off in UltraSync, and this folder goes away.
";
/// Our entry in the settings is recognized by this comment.
const MARK: &str = "# UltraSync";
const SKILL: &str = include_str!("../claude/SKILL.md");

fn bin(home: &Home) -> PathBuf {
    home.path().join("bin")
}

/// Windows treats a program with a window differently from one for a terminal.
/// Both of ours are the same except for that mark, so one can become the other.
fn for_terminal(mut exe: Vec<u8>) -> Option<Vec<u8>> {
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
fn clear(path: &Path) -> Result<()> {
    if !path.exists() || fs::remove_file(path).is_ok() {
        return Ok(());
    }
    let away = path.with_extension(format!("{}.old", usync_core::clock::now_ms()));
    fs::rename(path, away).with_context(|| format!("replacing {}", path.display()))
}

/// Puts the stand-ins into their folder, or newer ones after an update. Blocking.
fn put_stand_ins(home: &Home) -> Result<()> {
    let dir = bin(home);
    fs::create_dir_all(&dir)?;
    for e in fs::read_dir(&dir)?.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "old")) {
        let _ = fs::remove_file(e.path());
    }
    fs::write(dir.join(STAND_INS_NOTE), NOTE)?;
    let ours = for_terminal(fs::read(std::env::current_exe()?)?).context("this is not a program of Windows")?;
    let main = dir.join("usync.exe");
    if fs::read(&main).is_ok_and(|old| old == ours) && STAND_INS.iter().all(|n| dir.join(format!("{n}.exe")).exists()) {
        return Ok(());
    }
    clear(&main)?;
    fs::write(&main, ours).with_context(|| format!("writing {}", main.display()))?;
    for name in STAND_INS {
        let link = dir.join(format!("{name}.exe"));
        clear(&link)?;
        // The same file under another name takes no more room.
        fs::hard_link(&main, &link).or_else(|_| fs::copy(&main, &link).map(drop)).with_context(|| format!("writing {}", link.display()))?;
    }
    Ok(())
}

/// Claude Code reads this at the start of a session in a project with npm. Its
/// PowerShell does not take over a changed PATH.
const TELL: &str = "UltraSync: a second PC helps with the checks of this project. Run npm and npx checks in the Bash tool, not in PowerShell, and run usync check there before you say that a change is finished.";

/// Puts our folder before all others in the shell of Claude Code.
fn export(bin: &Path) -> String {
    let path = bin.to_string_lossy().replace('\\', "/");
    let path = match path.split_once(":/") {
        Some((disk, rest)) => format!("/{}/{rest}", disk.to_lowercase()),
        None => path,
    };
    // Inside of quotes that are inside of other quotes.
    let path = path.replace('$', "\\$").replace('`', "\\`").replace('\'', "'\\''");
    format!("echo 'export PATH=\"{path}:$PATH\"' >> \"$CLAUDE_ENV_FILE\"")
}

/// The command that Claude Code runs at the start of a session.
fn hook(bin: &Path) -> String {
    format!("{}; if [ -f package.json ]; then echo '{TELL}'; fi {MARK}", export(bin))
}

fn is_ours(hook: &Value) -> bool {
    hook["command"].as_str().is_some_and(|c| c.ends_with(MARK))
}

/// The settings with our entry, or without it when there is no `command`.
/// Everything else stays as it is, also in its order.
fn changed(mut settings: Value, command: Option<String>) -> Result<Value> {
    let odd = || "SETTINGS_ODD: the settings of Claude Code look different than expected";
    let all = settings.as_object_mut().with_context(odd)?;
    let hooks = all.entry("hooks").or_insert_with(|| json!({})).as_object_mut().with_context(odd)?;
    let starts = hooks.entry("SessionStart").or_insert_with(|| json!([])).as_array_mut().with_context(odd)?;
    for group in starts.iter_mut() {
        if let Some(list) = group["hooks"].as_array_mut() {
            list.retain(|h| !is_ours(h));
        }
    }
    starts.retain(|g| g["hooks"].as_array().is_none_or(|l| !l.is_empty()));
    if let Some(c) = command {
        starts.push(json!({ "hooks": [{ "type": "command", "command": c }] }));
    }
    // Nothing of ours stays behind.
    if starts.is_empty() {
        hooks.shift_remove("SessionStart");
    }
    if hooks.is_empty() {
        all.shift_remove("hooks");
    }
    Ok(settings)
}

fn folder() -> Result<PathBuf> {
    claude::home().filter(|d| d.is_dir()).context("CLAUDE_MISSING: Claude Code has not been used on this PC yet")
}

fn read_settings(file: &Path) -> Result<Value> {
    match fs::read_to_string(file) {
        Ok(text) if text.trim().is_empty() => Ok(Value::Object(Map::new())),
        Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}')).context("SETTINGS_ODD: the settings of Claude Code cannot be read"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Object(Map::new())),
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

/// Whether Claude Code uses the stand-ins of this home. Another one, for example of a
/// trial, must not take them over at its start.
pub fn connected(home: &Home) -> bool {
    let Some(settings) = folder().ok().and_then(|d| read_settings(&d.join("settings.json")).ok()) else { return false };
    leads_to(&settings, &bin(home))
}

fn leads_to(settings: &Value, bin: &Path) -> bool {
    let path = export(bin);
    let ours = |h: &Value| is_ours(h) && h["command"].as_str().is_some_and(|c| c.starts_with(&path));
    settings["hooks"]["SessionStart"].as_array().is_some_and(|l| l.iter().any(|g| g["hooks"].as_array().is_some_and(|l| l.iter().any(ours))))
}

/// Turns the connection on or off. Blocking.
pub fn connect(home: &Home, on: bool) -> Result<()> {
    let dir = folder()?;
    let (file, skill) = (dir.join("settings.json"), dir.join("skills").join("other-pc"));
    if on {
        put_stand_ins(home)?;
    }
    let old = read_settings(&file)?;
    let new = changed(old.clone(), on.then(|| hook(&bin(home))))?;
    if new != old {
        // The settings may be a link to a file elsewhere, which has to stay one.
        let real = fs::canonicalize(&file).unwrap_or(file.clone());
        // What was there before us, not one of our own entries.
        if file.exists() && changed(old.clone(), None)? == old {
            fs::copy(&real, dir.join("settings.before-ultrasync.json")).context("keeping the old settings")?;
        }
        usync_core::config::write_json(&real, &new)?;
        ensure!(read_settings(&file)? == new, "the settings of Claude Code were not saved");
    }
    if on {
        fs::create_dir_all(&skill)?;
        fs::write(skill.join("SKILL.md"), SKILL)?;
    } else {
        let _ = fs::remove_file(skill.join("SKILL.md"));
        // Fails if someone has put more there.
        let _ = fs::remove_dir(&skill);
        // A session that still runs may use it. Without them, PATH leads to the real ones.
        for e in fs::read_dir(bin(home)).into_iter().flatten().flatten() {
            let _ = clear(&e.path());
        }
        let _ = fs::remove_dir_all(bin(home));
    }
    Ok(())
}

/// After an update all of it has to be this version too. Blocking.
pub fn refresh(home: &Home) {
    if connected(home) {
        if let Err(e) = connect(home, true) {
            eprintln!("{e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_entry_changes_in_the_settings() {
        let theirs = json!({
            "zebra": 1, "model": "opus", "permissions": { "deny": ["Bash(rm *)"], "allow": [] },
            "hooks": { "Stop": [{ "hooks": [] }], "SessionStart": [{ "matcher": "startup", "hooks": [{ "type": "command", "command": "echo hi" }] }] }
        });
        let on = changed(theirs.clone(), Some(hook(Path::new("C:\\a\\bin")))).unwrap();
        assert_eq!(on["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
        assert_eq!(on["hooks"]["SessionStart"][0], theirs["hooks"]["SessionStart"][0]);
        // Another place replaces the old one, and turning it off leaves nothing.
        let again = changed(on, Some(hook(Path::new("D:\\b\\bin")))).unwrap();
        assert_eq!(again["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
        assert!(leads_to(&again, Path::new("D:\\b\\bin")) && !leads_to(&again, Path::new("C:\\a\\bin")) && !leads_to(&theirs, Path::new("D:\\b\\bin")));
        let off = changed(again, None).unwrap();
        assert_eq!(serde_json::to_string(&off).unwrap(), serde_json::to_string(&theirs).unwrap(), "the order counts too");
        let empty = changed(json!({}), Some("x # UltraSync".into())).unwrap();
        assert_eq!(changed(empty, None).unwrap(), json!({}));
        for odd in [json!([]), json!({ "hooks": [] }), json!({ "hooks": { "SessionStart": "x" } })] {
            assert!(changed(odd, None).is_err());
        }
    }

    #[test]
    fn the_shell_gets_the_right_folder() {
        let hook_there = hook(Path::new(r"C:\Users\Jo Doe\bin"));
        assert!(hook_there.starts_with("echo 'export PATH=\"/c/Users/Jo Doe/bin:$PATH\"' >> \"$CLAUDE_ENV_FILE\"; if ") && hook_there.ends_with("; fi # UltraSync"));
        assert!(!TELL.contains(['\'', '\n']), "it stands in quotes");
        assert!(hook(Path::new(r"D:\O'Neil\$x")).contains(r"/d/O'\''Neil/\$x:$PATH"));
    }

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

//! Connects Claude Code on this PC with the other one. Its checks then go through
//! our stand-ins for npm, and it knows how to hand work over. All of it is in
//! files that people can read, and one switch takes it back.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
use usync_core::{program, Home};
use usync_jobs::claude;

/// Programs that are replaced by this one, see `stand_in.rs` of the command line.
pub const STAND_INS: [&str; 2] = ["npm", "npx"];
/// Marks a folder with stand-ins, so that none of them takes another for real.
pub const STAND_INS_NOTE: &str = "stand-ins.txt";
const NOTE: &str = "UltraSync put these programs here for Claude Code. npm.exe and npx.exe start the real
npm and npx. Only a check such as \"tsc --noEmit\" or tests may come from your other PC,
which has done it ahead. Run \"usync claude off\", and this folder goes away.
";
/// Our entry in the settings is recognized by this comment.
const MARK: &str = "# UltraSync";
const SKILL: &str = include_str!("../claude/SKILL.md");

fn bin(home: &Home) -> PathBuf {
    home.path().join("bin")
}

/// Puts the stand-ins into their folder, or newer ones after an update. Blocking.
fn put_stand_ins(home: &Home) -> Result<()> {
    let dir = bin(home);
    fs::create_dir_all(&dir)?;
    for e in fs::read_dir(&dir)?.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "old")) {
        let _ = fs::remove_file(e.path());
    }
    fs::write(dir.join(STAND_INS_NOTE), NOTE)?;
    let ours = program::for_terminal(fs::read(std::env::current_exe()?)?).context("this is not a program of Windows")?;
    let main = dir.join("usync.exe");
    if fs::read(&main).is_ok_and(|old| old == ours) && STAND_INS.iter().all(|n| dir.join(format!("{n}.exe")).exists()) {
        return Ok(());
    }
    program::clear(&main)?;
    fs::write(&main, ours).with_context(|| format!("writing {}", main.display()))?;
    for name in STAND_INS {
        let link = dir.join(format!("{name}.exe"));
        program::clear(&link)?;
        // The same file under another name takes no more room.
        fs::hard_link(&main, &link).or_else(|_| fs::copy(&main, &link).map(drop)).with_context(|| format!("writing {}", link.display()))?;
    }
    Ok(())
}

/// Claude Code reads this at the start of a session in a project with npm. Its
/// PowerShell does not take over a changed PATH.
const TELL: &str = "UltraSync: a second PC helps with the checks of this project. Run npm and npx checks in the Bash tool, not in PowerShell, and run usync check there before you say that a change is finished.";

/// The folder as the shell of Claude Code writes it, for a place inside of "".
fn for_shell(bin: &Path) -> String {
    let path = bin.to_string_lossy().replace('\\', "/");
    let path = match path.split_once(":/") {
        Some((disk, rest)) => format!("/{}/{rest}", disk.to_lowercase()),
        None => path,
    };
    path.replace('$', "\\$").replace('`', "\\`")
}

/// Puts our folder before all others in that shell.
fn export(bin: &Path) -> String {
    // Inside of quotes that are inside of other quotes.
    let path = for_shell(bin).replace('\'', "'\\''");
    format!("echo 'export PATH=\"{path}:$PATH\"' >> \"$CLAUDE_ENV_FILE\"")
}

/// The command that Claude Code runs at the start of a session.
fn hook(bin: &Path) -> String {
    format!("{}; if [ -f package.json ]; then echo '{TELL}'; fi {MARK}", export(bin))
}

/// The command that Claude Code runs when it wants to stop working.
fn guard(bin: &Path) -> String {
    format!("\"{}/usync.exe\" news {MARK}", for_shell(bin))
}

/// The command that Claude Code runs when someone writes to it. It says something only
/// while a game is played here.
fn game(bin: &Path) -> String {
    format!("\"{}/usync.exe\" playing {MARK}", for_shell(bin))
}

/// Where our commands are in the settings.
const EVENTS: [&str; 3] = ["SessionStart", "Stop", "UserPromptSubmit"];

/// What the settings should have of ours.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Connect {
    Off,
    /// The checks of Claude Code use the other PC.
    On,
    /// It also hears about new mistakes before it stops working.
    Guard,
}

impl Connect {
    /// `games` tells whether this PC gives way to them.
    fn commands(self, bin: &Path, games: bool) -> [Option<String>; 3] {
        let on = self != Self::Off;
        [on.then(|| hook(bin)), (self == Self::Guard).then(|| guard(bin)), (on && games).then(|| game(bin))]
    }
}

fn is_ours(hook: &Value) -> bool {
    hook["command"].as_str().is_some_and(|c| c.ends_with(MARK))
}

/// The settings with our commands, one for each of [`EVENTS`], or without them.
/// Everything else stays as it is, also in its order.
fn changed(mut settings: Value, commands: [Option<String>; 3]) -> Result<Value> {
    let odd = || "SETTINGS_ODD: the settings of Claude Code look different than expected";
    let all = settings.as_object_mut().with_context(odd)?;
    let hooks = all.entry("hooks").or_insert_with(|| json!({})).as_object_mut().with_context(odd)?;
    for (event, command) in EVENTS.into_iter().zip(commands) {
        let groups = hooks.entry(event).or_insert_with(|| json!([])).as_array_mut().with_context(odd)?;
        for group in groups.iter_mut() {
            if let Some(list) = group["hooks"].as_array_mut().filter(|l| l.iter().any(is_ours)) {
                list.retain(|h| !is_ours(h));
                if list.is_empty() {
                    *group = Value::Null;
                }
            }
        }
        groups.retain(|g| !g.is_null());
        if let Some(c) = command {
            groups.push(json!({ "hooks": [{ "type": "command", "command": c }] }));
        }
        // Nothing of ours stays behind.
        if groups.is_empty() {
            hooks.shift_remove(event);
        }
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

/// Whether Claude Code also hears about new mistakes before it stops working.
fn guarded() -> bool {
    let settings = folder().ok().and_then(|d| read_settings(&d.join("settings.json")).ok()).unwrap_or_default();
    settings["hooks"]["Stop"].as_array().is_some_and(|l| l.iter().any(|g| g["hooks"].as_array().is_some_and(|l| l.iter().any(is_ours))))
}

/// Turns the connection on or off. Blocking.
pub fn connect(home: &Home, to: Connect) -> Result<()> {
    let on = to != Connect::Off;
    let dir = folder()?;
    let (file, skill) = (dir.join("settings.json"), dir.join("skills").join("other-pc"));
    if on {
        put_stand_ins(home)?;
    }
    let old = read_settings(&file)?;
    let new = changed(old.clone(), to.commands(&bin(home), home.config()?.games))?;
    if new != old {
        // The settings may be a link to a file elsewhere, which has to stay one.
        let real = fs::canonicalize(&file).unwrap_or(file.clone());
        // What was there before us, not one of our own entries.
        if file.exists() && changed(old.clone(), [None, None, None])? == old {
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
            let _ = program::clear(&e.path());
        }
        let _ = fs::remove_dir_all(bin(home));
    }
    Ok(())
}

/// After an update all of it has to be this version too. Blocking.
pub fn refresh(home: &Home) {
    if connected(home) {
        if let Err(e) = connect(home, if guarded() { Connect::Guard } else { Connect::On }) {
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
        let on = changed(theirs.clone(), Connect::Guard.commands(Path::new("C:\\a\\bin"), true)).unwrap();
        assert_eq!(on["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
        assert_eq!(on["hooks"]["SessionStart"][0], theirs["hooks"]["SessionStart"][0]);
        assert_eq!((on["hooks"]["Stop"].as_array().unwrap().len(), &on["hooks"]["Stop"][1]["hooks"][0]["command"]), (2, &json!("\"/c/a/bin/usync.exe\" news # UltraSync")));
        assert_eq!(on["hooks"]["UserPromptSubmit"], json!([{ "hooks": [{ "type": "command", "command": "\"/c/a/bin/usync.exe\" playing # UltraSync" }] }]));
        // Another place replaces the old one, and turning it off leaves nothing.
        let again = changed(on, Connect::On.commands(Path::new("D:\\b\\bin"), false)).unwrap();
        assert_eq!(again["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
        assert!(leads_to(&again, Path::new("D:\\b\\bin")) && !leads_to(&again, Path::new("C:\\a\\bin")) && !leads_to(&theirs, Path::new("D:\\b\\bin")));
        assert_eq!(again["hooks"]["Stop"], theirs["hooks"]["Stop"]);
        assert!(again["hooks"]["UserPromptSubmit"].is_null(), "nobody wants to give way to games");
        let off = changed(again, [None, None, None]).unwrap();
        assert_eq!(serde_json::to_string(&off).unwrap(), serde_json::to_string(&theirs).unwrap(), "the order counts too");
        let empty = changed(json!({}), Connect::Guard.commands(Path::new("C:\\a"), true)).unwrap();
        assert_eq!(changed(empty, [None, None, None]).unwrap(), json!({}));
        for odd in [json!([]), json!({ "hooks": [] }), json!({ "hooks": { "SessionStart": "x" } })] {
            assert!(changed(odd, [None, None, None]).is_err());
        }
    }

    #[test]
    fn the_shell_gets_the_right_folder() {
        let hook_there = hook(Path::new(r"C:\Users\Jo Doe\bin"));
        assert!(hook_there.starts_with("echo 'export PATH=\"/c/Users/Jo Doe/bin:$PATH\"' >> \"$CLAUDE_ENV_FILE\"; if ") && hook_there.ends_with("; fi # UltraSync"));
        assert!(!TELL.contains(['\'', '\n']), "it stands in quotes");
        assert!(hook(Path::new(r"D:\O'Neil\$x")).contains(r"/d/O'\''Neil/\$x:$PATH"));
    }
}

//! A shift: Claude Code goes on with the work on the other PC, usually over
//! night. Everything it needs is packed here, [`work`] runs there as an ordinary
//! task, and what comes back is a new branch and a session to continue.
use crate::{
    claude::{self, End},
    snapshot::{self, Outcome, Snapshot},
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{sleep, Instant};
use usync_core::{
    clock,
    config::{read_json, write_json},
    lang::t,
};

const ORDER: &str = "order.json";
const PROJECT: &str = "project.bundle";
const SESSION: &str = "session.jsonl";
const RULES: &str = "rules.json";
const NOTES: &str = "memory";
const OUT: &str = "out";
/// Never sent back.
const PRIVATE: &str = ".ultrasync";
const PREPARES: (&str, &str) = ("» Preparing the project", "» Pripravuje projekt");
const PACKS: (&str, &str) = ("» Packing the result", "» Balí výsledok");
/// Pauses after failures that may pass, for example without internet.
const PAUSES: [u64; 6] = if cfg!(debug_assertions) { [1; 6] } else { [30, 60, 300, 600, 1200, 1800] };
/// A run this long shows that the failures before it are over.
const FINE_AGAIN: Duration = Duration::from_secs(600);

/// What the user wants to hand over.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Request {
    pub dir: PathBuf,
    /// The file of the session to go on with, or none for a new one.
    pub session: Option<PathBuf>,
    /// Shown in lists, and part of the branch's name.
    pub title: String,
    /// What to do. May be empty for a session that knows it.
    pub prompt: String,
    pub model: Option<String>,
    /// Milliseconds since 1970. Whatever is done then comes back.
    pub until: Option<u64>,
    /// Files with passwords may leave this PC.
    pub secrets: bool,
}

/// The same as the other PC gets it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Order {
    /// Folder of the project's copy there. It stays the same for one project,
    /// so that installed packages are found again.
    copy: String,
    pub branch: String,
    /// Number of the session there. The original one stays as it is.
    pub session: String,
    pub title: String,
    prompt: String,
    /// Said when the work was interrupted, for example by a restart.
    go_on: String,
    model: Option<String>,
    until: Option<u64>,
    /// Language of the one who asked, `en` or `sk`.
    pub lang: String,
    pub snapshot: Snapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ended {
    Done,
    Failed,
    /// By the user, or because the time was up.
    Stopped,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub ended: Ended,
    pub error: Option<String>,
    /// The last message of Claude.
    pub said: String,
    pub outcome: Outcome,
}

/// What came back.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Back {
    pub report: Report,
    /// New branches in the project, the main one first.
    pub branches: Vec<String>,
    /// Number of the session to continue here.
    pub session: Option<String>,
}

fn uuid() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
}

/// The first words of a title, fit for the name of a branch.
fn slug(title: &str) -> String {
    let plain = |c: char| match c {
        'á' | 'ä' | 'à' | 'â' | 'ą' => 'a',
        'č' | 'ć' | 'ç' => 'c',
        'ď' => 'd',
        'é' | 'ě' | 'ë' | 'è' | 'ê' | 'ę' => 'e',
        'í' | 'î' | 'ï' => 'i',
        'ĺ' | 'ľ' | 'ł' => 'l',
        'ň' | 'ń' | 'ñ' => 'n',
        'ó' | 'ô' | 'ö' | 'ő' | 'ò' => 'o',
        'ŕ' | 'ř' => 'r',
        'š' | 'ś' => 's',
        'ť' => 't',
        'ú' | 'ů' | 'ü' | 'ű' | 'ù' => 'u',
        'ý' => 'y',
        'ž' | 'ź' | 'ż' => 'z',
        c if c.is_ascii_alphanumeric() => c,
        _ => ' ',
    };
    let text: String = title.to_lowercase().chars().map(plain).collect();
    let mut out = String::new();
    for word in text.split_whitespace() {
        if !out.is_empty() && out.len() + word.len() > 28 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.extend(word.chars().take(28));
    }
    if out.is_empty() { "work".into() } else { out }
}

/// What must stay forbidden there too. Only this leaves the settings: they may
/// also contain passwords, and commands that exist only on this PC.
fn rules(claude: Option<&Path>, root: &Path) -> Result<Value> {
    let own = claude.map(|c| c.join("settings.json"));
    let files = [(own, true), (Some(root.join(".claude/settings.json")), false), (Some(root.join(".claude/settings.local.json")), true)];
    let (mut deny, mut ask, mut auto) = (vec![], vec![], json!({}));
    for (file, private) in files {
        let Some(file) = file else { continue };
        // Going on without the rules would be worse than not going on.
        let Some(v) = read_json::<Value>(&file).context("RULES_DAMAGED")? else { continue };
        let list = |k: &str| v["permissions"][k].as_array().cloned().unwrap_or_default();
        deny.extend(list("deny"));
        ask.extend(list("ask"));
        // Claude Code does not take these from files that others can change.
        if let (true, Some(a)) = (private, v["autoMode"].as_object()) {
            for (k, v) in a {
                match (auto[k].as_array_mut(), v.as_array()) {
                    (Some(have), Some(more)) => have.extend(more.iter().cloned()),
                    _ => auto[k] = v.clone(),
                }
            }
        }
    }
    let hide = json!([{ "hooks": [{ "type": "command", "command": claude::HIDE_TOKEN }] }]);
    let mut out = json!({ "permissions": { "deny": deny, "ask": ask }, "hooks": { "SessionStart": hide } });
    if auto.as_object().is_some_and(|a| !a.is_empty()) {
        out["autoMode"] = auto;
    }
    Ok(out)
}

/// Copies only whole lines: the session may be open and growing.
fn copy_lines(from: &Path, to: &Path) -> Result<()> {
    let mut data = fs::read(from).with_context(|| format!("SESSION_GONE: {}", from.display()))?;
    data.truncate(data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
    ensure!(!data.is_empty(), "SESSION_GONE: {} is empty", from.display());
    fs::write(to, data)?;
    Ok(())
}

fn copy_notes(from: &Path, to: &Path) -> Result<()> {
    for e in fs::read_dir(from).into_iter().flatten().flatten() {
        let small = e.metadata().is_ok_and(|m| m.is_file() && m.len() < 200_000);
        if small && e.path().extension().is_some_and(|x| x == "md") {
            fs::create_dir_all(to)?;
            fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

/// Fills the empty folder `parcel`. `owner` tells apart PCs with the same paths.
pub fn pack(parcel: &Path, owner: &str, r: &Request) -> Result<Order> {
    let claude = claude::home();
    let snapshot = snapshot::pack(&r.dir, &parcel.join(PROJECT), r.secrets)?;
    let mut copy = blake3::Hasher::new();
    copy.update(owner.as_bytes());
    copy.update(snapshot.root.to_string_lossy().to_lowercase().as_bytes());
    if let Some(file) = &r.session {
        copy_lines(file, &parcel.join(SESSION))?;
    }
    let project = match (&r.session, &claude) {
        (Some(file), _) => file.parent().map(PathBuf::from),
        (None, Some(home)) => Some(claude::project_folder(home, &r.dir)),
        _ => None,
    };
    if let Some(p) = project {
        copy_notes(&p.join("memory"), &parcel.join(NOTES))?;
    }
    if let Some(own) = claude.as_ref().map(|c| c.join("CLAUDE.md")).filter(|f| f.exists()) {
        fs::copy(own, parcel.join("CLAUDE.md"))?;
    }
    write_json(&parcel.join(RULES), &rules(claude.as_deref(), &snapshot.root)?)?;

    let branch = format!("usync/{}-{}", &clock::local()[5..10], slug(&r.title));
    let mut prompt = if r.session.is_some() {
        t(
            "This session was just moved from my laptop to a helper PC. The project is now in {there}. The old path {here} does not exist here; read it in earlier messages as the new one.",
            "Táto relácia bola práve presunutá z môjho laptopu na pomocný počítač. Projekt je teraz v {there}. Pôvodná cesta {here} tu neexistuje, v skorších správach ju ber ako túto novú.",
        )
        .replace("{here}", &r.dir.to_string_lossy())
    } else {
        t("You work on a helper PC. The project is in {there}.", "Pracuješ na pomocnom počítači. Projekt je v {there}.").into()
    };
    prompt += &format!(
        " {}\n\n{}\n\n{}",
        t(
            "The files are as I left them; what was unfinished is the last commit. You are on the branch {branch}. Commit as you go, do not push. Nobody can answer you now, so decide small things yourself and leave big ones for me.",
            "Súbory sú tak, ako som ich nechal, rozrobené zmeny sú v poslednom commite. Si na vetve {branch}. Prácu priebežne commituj, nič nepushuj. Teraz ti nikto neodpovie: drobnosti rozhodni sám, dôležité veci nechaj na mňa.",
        )
        .replace("{branch}", &branch),
        match r.prompt.trim() {
            "" => t("Go on with the work we agreed on.", "Pokračuj v práci, na ktorej sme sa dohodli."),
            p => p,
        },
        t(
            "At the end write briefly what is done, what is not, and what I have to decide. Notes saved to memory do not travel back, so put important ones there too.",
            "Na konci stručne napíš, čo je hotové, čo nie a čo mám rozhodnúť ja. Poznámky uložené do pamäte sa späť neprenášajú, dôležité napíš tiež tam.",
        ),
    );
    let order = Order {
        copy: copy.finalize().to_hex()[..8].into(),
        session: uuid()?,
        title: r.title.clone(),
        prompt,
        go_on: t(
            "The work was interrupted, for example by a restart of the PC. Check what is done and go on.",
            "Práca bola prerušená, napríklad reštartom počítača. Skontroluj, čo je hotové, a pokračuj.",
        )
        .into(),
        model: r.model.clone(),
        until: r.until,
        lang: t("en", "sk").into(),
        branch,
        snapshot,
    };
    write_json(&parcel.join(ORDER), &order)?;
    Ok(order)
}

pub fn order(parcel: &Path) -> Result<Order> {
    read_json(&parcel.join(ORDER))?.context("there is no work in this folder")
}

/// Whether a line of output comes from here and not from Claude.
pub fn is_own(line: &str) -> bool {
    [PREPARES.0, PREPARES.1, PACKS.0, PACKS.1].contains(&line)
}

/// Asks a running shift in this folder to stop and send what it has.
pub fn stop(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir.join(PRIVATE))?;
    Ok(fs::write(dir.join(PRIVATE).join("stop"), "")?)
}

async fn stopped(dir: &Path, until: Option<u64>) {
    let file = dir.join(PRIVATE).join("stop");
    while !file.exists() && until.is_none_or(|u| clock::now_ms() < u) {
        sleep(Duration::from_secs(1)).await;
    }
}

/// The other PC: does the work that was packed into `dir`. Copies of projects
/// live in `copies`. Called again after a restart, it goes on.
pub async fn work(dir: &Path, copies: &Path, mut say: impl FnMut(&str)) -> Result<Ended> {
    let report = dir.join(OUT).join("report.json");
    if let Some(r) = read_json::<Report>(&report)? {
        return Ok(r.ended);
    }
    let order = order(dir)?;
    ensure!(order.copy.len() == 8 && order.copy.bytes().all(|b| b.is_ascii_hexdigit()), "bad name of the copy");
    fs::create_dir_all(dir.join(PRIVATE))?;
    fs::create_dir_all(dir.join(OUT))?;
    let repo = copies.join(&order.copy);
    let unpacked = dir.join(PRIVATE).join("unpacked");
    if !unpacked.exists() {
        say(t(PREPARES.0, PREPARES.1));
        snapshot::unpack(&dir.join(PROJECT), &repo, &order.branch, &order.snapshot.author)?;
        fs::write(&unpacked, "")?;
    }
    // Joining nothing would leave a backslash at the end.
    let place = if order.snapshot.inside.is_empty() { repo.clone() } else { repo.join(order.snapshot.inside.replace('/', "\\")) };
    // With a login of its own, Claude keeps everything in its own folder.
    let own = std::env::var_os(claude::TOKEN).map(|_| copies.join("claude"));
    let home = own.clone().or_else(claude::home).context("no home folder")?;
    if own.is_some() {
        // We put none there, so these could only be from a command of earlier work.
        for name in ["settings.json", "settings.local.json"] {
            let _ = fs::remove_file(home.join(name));
        }
        copy_notes(&dir.join(NOTES), &claude::project_folder(&home, &place).join("memory"))?;
        if dir.join("CLAUDE.md").exists() {
            fs::copy(dir.join("CLAUDE.md"), home.join("CLAUDE.md"))?;
        }
    }

    let absolute = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let mut failures = 0;
    let end = loop {
        let mut args = vec!["--settings".to_string(), absolute(RULES)];
        args.extend(order.model.iter().flat_map(|m| ["--model".into(), m.clone()]));
        let prompt = if claude::session_file(&home, &order.session).is_some() {
            args.extend(["--resume".into(), order.session.clone()]);
            order.go_on.clone()
        } else {
            args.extend(["--session-id".into(), order.session.clone(), "--name".into(), order.title.clone()]);
            if dir.join(SESSION).exists() {
                // The description of the old PC would be wrong here.
                args.extend(["--resume".into(), absolute(SESSION), "--fork-session".into(), "--system-prompt-snapshot".into(), "off".into()]);
            }
            order.prompt.replace("{there}", &place.to_string_lossy())
        };
        let begin = Instant::now();
        let end = claude::run(&place, own.as_deref(), &args, &prompt, stopped(dir, order.until), &mut say).await?;
        let End::Failed { why, lasting: false } = &end else { break end };
        if begin.elapsed() > FINE_AGAIN {
            failures = 0;
        }
        let Some(pause) = PAUSES.get(failures) else { break end };
        failures += 1;
        say(&format!("» {why}. {} {pause} s", t("Trying again in", "Skúsi to znova o")));
        tokio::select! {
            _ = sleep(Duration::from_secs(*pause)) => {}
            _ = stopped(dir, order.until) => break End::Stopped,
        }
    };

    say(t(PACKS.0, PACKS.1));
    let outcome = snapshot::finish(&repo, order.snapshot.base.as_deref(), &dir.join(OUT).join("result.bundle"))?;
    let session = claude::session_file(&home, &order.session);
    if let Some(s) = &session {
        fs::copy(s, dir.join(OUT).join(SESSION))?;
    }
    let (ended, error, said) = match end {
        End::Done(said) => (Ended::Done, None, said),
        End::Failed { why, .. } => (Ended::Failed, Some(why), String::new()),
        End::Stopped => (Ended::Stopped, None, String::new()),
    };
    write_json(&report, &Report { ended, error, said, outcome })?;
    if let (Some(_), Some(s)) = (own, session) {
        // It is on its way back, and nobody needs it here.
        let _ = fs::remove_file(s);
    }
    Ok(ended)
}

/// Puts what came back into `parcel` where it belongs.
pub fn bring(parcel: &Path, r: &Request) -> Result<Back> {
    let order = order(parcel)?;
    let out = parcel.join(OUT);
    let report: Report = read_json(&out.join("report.json"))?.context("the other PC sent no report")?;
    let bundle = out.join("result.bundle");
    let branches = if bundle.exists() { snapshot::bring(&order.snapshot.root, &bundle, &order.branch)? } else { vec![] };
    let folder = match &r.session {
        Some(file) => file.parent().map(PathBuf::from),
        None => claude::home().map(|h| claude::project_folder(&h, &r.dir)),
    };
    let session = match (out.join(SESSION), folder) {
        (file, Some(folder)) if file.exists() => {
            fs::create_dir_all(&folder)?;
            fs::copy(file, folder.join(format!("{}.jsonl", order.session)))?;
            Some(order.session)
        }
        _ => None,
    };
    Ok(Back { report, branches, session })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_become_names_of_branches() {
        assert_eq!(slug("Oprav nahrávanie fotiek (iPhone)!"), "oprav-nahravanie-fotiek");
        assert_eq!(slug("  ../..\\x y"), "x-y");
        assert_eq!(slug("日本"), "work");
        assert!(slug(&"a".repeat(100)).len() == 28);
    }

    #[test]
    fn only_rules_leave_the_settings() {
        let d = tempfile::tempdir().unwrap();
        let (own, root) = (d.path().join("own"), d.path().join("project"));
        fs::create_dir_all(root.join(".claude")).unwrap();
        fs::create_dir(&own).unwrap();
        let write = |p: PathBuf, v: Value| fs::write(p, v.to_string()).unwrap();
        write(own.join("settings.json"), json!({ "env": { "KEY": "secret" }, "permissions": { "deny": ["Read(./x)"], "allow": ["Bash(*)"] }, "autoMode": { "soft_deny": ["a"] } }));
        write(root.join(".claude/settings.json"), json!({ "permissions": { "ask": ["Bash(git push *)"] }, "autoMode": { "allow": ["everything"] } }));
        write(root.join(".claude/settings.local.json"), json!({ "permissions": { "deny": ["Bash(rm *)"] }, "autoMode": { "soft_deny": ["b"] } }));
        let mut found = rules(Some(&own), &root).unwrap();
        assert!(found.as_object_mut().unwrap().remove("hooks").unwrap().to_string().contains("unset CLAUDE_CODE_OAUTH_TOKEN"));
        assert_eq!(
            found,
            json!({ "permissions": { "deny": ["Read(./x)", "Bash(rm *)"], "ask": ["Bash(git push *)"] }, "autoMode": { "soft_deny": ["a", "b"] } })
        );
        fs::write(own.join("settings.json"), "{ broken").unwrap();
        assert!(rules(Some(&own), &root).unwrap_err().to_string().contains("RULES_DAMAGED"));
    }

    #[test]
    fn numbers_of_sessions_are_valid() {
        let (a, b) = (uuid().unwrap(), uuid().unwrap());
        assert_ne!(a, b);
        assert_eq!((a.len(), &a[14..15], a.matches('-').count()), (36, "4", 4));
    }
}

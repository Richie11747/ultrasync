//! `usync check --browser`: the browser tests of a project (Playwright) on both PCs.
//! Each gets some of the files, so that both are done at about the same time. Only a
//! success of the other PC counts: what failed there runs here again.
//!
//! Tests may need what earlier files have left behind, for example results that one of
//! them has published. Nobody can tell that from outside, so a division has to prove
//! itself: a failure in a new one counts only after the same file has failed together
//! with all files before it. The first division in which everything was fine is kept.
//! If two of them were wrong, the other PC gets all files from then on.
use crate::stand_in::{Local, OFF};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::windows::process::CommandExt,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use usync_app::Plan;
use usync_core::{
    config::{read_json, write_json},
    Home,
};

/// Milliseconds for a test that has never run.
const UNKNOWN: u64 = 5000;
/// Projects whose times are remembered.
const MAX: usize = 20;
/// Exit code for: the packages of this project are not there yet.
const NO_PACKAGES: i32 = 97;
/// The first time, the other PC has to download the browser.
const DOWNLOAD: Duration = Duration::from_secs(600);

/// What is known about one file with tests.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct File {
    /// Milliseconds that it takes here and there.
    here: u64,
    there: u64,
    /// Files before it, one of which it cannot do without.
    needs: BTreeSet<String>,
}

type Files = BTreeMap<String, File>;

/// What is known about the browser tests of one project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Project {
    files: Files,
    /// The files of this PC in a division where everything was fine, and of the other.
    good: Option<(Vec<String>, Vec<String>)>,
    /// Divisions that tore apart what belongs together.
    wrong: u32,
}

/// After so many wrong ones nobody tries another.
const WRONG: u32 = 2;

impl Project {
    /// Who runs what, and whether a failure in it counts as it is. `order` has all files
    /// of the project in the order in which they run.
    fn divide(&self, order: &[String], files: &Files) -> (Vec<String>, Vec<String>, bool) {
        let sorted = |list: &[String]| order.iter().filter(|f| list.contains(f)).cloned().collect::<Vec<_>>();
        if let Some((here, there)) = self.good.as_ref().filter(|(a, b)| a.len() + b.len() == order.len() && order.iter().all(|f| a.contains(f) || b.contains(f))) {
            return (sorted(here), sorted(there), true);
        }
        if self.wrong >= WRONG {
            return (vec![], order.to_vec(), true);
        }
        let (here, there) = share(files);
        (sorted(&here), sorted(&there), false)
    }
}

/// These files with those before them in `order`, without which they may fail.
fn with_earlier(order: &[String], files: &BTreeSet<String>) -> Vec<String> {
    let end = order.iter().rposition(|f| files.contains(f)).map_or(0, |i| i + 1);
    order[..end].to_vec()
}

/// A line about one test: its file and the rest, `[chromium] › a.spec.ts:4:1 › it works`.
fn file_of(line: &str) -> Option<(String, &str)> {
    let mut parts = line.splitn(3, " › ");
    let (_, place, rest) = (parts.next().filter(|p| p.trim_end().ends_with(']'))?, parts.next()?, parts.next()?);
    let mut place = place.rsplitn(3, ':');
    let (_, _, file) = (place.next()?, place.next()?, place.next()?);
    Some((file.replace('\\', "/"), rest))
}

/// The files with the number of their tests, in the order in which they run, from
/// `playwright test --list`.
fn listed(output: &str) -> Vec<(String, u64)> {
    let mut all: Vec<(String, u64)> = vec![];
    for (file, _) in output.lines().filter_map(file_of) {
        match all.iter_mut().find(|f| f.0 == file) {
            Some(f) => f.1 += 1,
            None => all.push((file, 1)),
        }
    }
    all
}

/// The time at the end of a line, `(3.6s)`.
fn time_of(rest: &str) -> Option<u64> {
    let t = rest.trim_end().strip_suffix(')')?.rsplit_once('(')?.1;
    let end = t.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let unit = match &t[end..] {
        "ms" => 1.0,
        "s" => 1000.0,
        "m" => 60_000.0,
        _ => return None,
    };
    Some((t[..end].parse::<f64>().ok()? * unit) as u64)
}

/// What the tests said about each file.
#[derive(Debug, Default, PartialEq)]
struct Seen {
    ms: u64,
    failed: bool,
}

fn read(output: &str, files: &[String]) -> BTreeMap<String, Seen> {
    let mut all = BTreeMap::<String, Seen>::new();
    for line in output.lines().map(usync_app::plain) {
        let Some((path, rest)) = file_of(&line) else { continue };
        let same = |f: &&String| path == **f || path.ends_with(&format!("/{f}"));
        let (Some(file), Some(mark)) = (files.iter().find(same), line.split_whitespace().next()) else { continue };
        // The last one was left out.
        if ["ok", "✓", "x", "✘", "-"].contains(&mark) {
            let seen = all.entry(file.clone()).or_default();
            seen.ms += time_of(rest).unwrap_or(0);
            seen.failed |= ["x", "✘"].contains(&mark);
        }
    }
    all
}

/// Gives each file to the PC that is done with it first, the longest ones first. Those
/// that need each other stay together.
fn share(files: &Files) -> (Vec<String>, Vec<String>) {
    let mut groups: Vec<BTreeSet<&String>> = vec![];
    for (name, f) in files {
        let mut all: BTreeSet<&String> = f.needs.iter().filter(|n| files.contains_key(*n)).chain([name]).collect();
        groups.retain(|g| {
            let other = g.is_disjoint(&all);
            if !other {
                all.extend(g);
            }
            other
        });
        groups.push(all);
    }
    let sum = |g: &BTreeSet<&String>, ms: fn(&File) -> u64| g.iter().map(|n| ms(&files[*n])).sum::<u64>();
    groups.sort_by_key(|g| std::cmp::Reverse(sum(g, |f| f.here.max(f.there))));
    let (mut here, mut there, mut a, mut b) = (vec![], vec![], 0, 0);
    for g in groups {
        let (x, y) = (sum(&g, |f| f.here), sum(&g, |f| f.there));
        if a + x <= b + y {
            a += x;
            here.extend(g.into_iter().cloned());
        } else {
            b += y;
            there.extend(g.into_iter().cloned());
        }
    }
    (here, there)
}

/// Playwright takes regular expressions for whole paths.
fn pattern(file: &str) -> String {
    let safe = |c: char| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '.' };
    format!("[\\\\/]{}$", file.chars().map(safe).collect::<String>())
}

/// Without names of files, because each PC gets its own.
fn options(words: &[String]) -> Vec<String> {
    const VALUES: [&str; 11] = ["-c", "--config", "--project", "-g", "--grep", "--grep-invert", "-j", "--workers", "--retries", "--timeout", "--repeat-each"];
    let value = |i: usize| i > 0 && VALUES.contains(&words[i - 1].as_str());
    words.iter().enumerate().filter(|(i, w)| w.starts_with('-') || value(*i)).map(|(_, w)| w.clone()).collect()
}

fn shell(dir: &Path, line: &str) -> std::process::Command {
    let mut c = usync_core::job::command("cmd.exe");
    c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{line}\"")).current_dir(dir).env(OFF, "1").stdin(Stdio::null());
    c
}

fn text(local: &Local, code: i32) -> String {
    local.said(code).map_or("(too much output)".into(), |s| s["output"].as_str().unwrap_or_default().to_string())
}

struct End {
    code: i32,
    output: String,
    time: Duration,
}

fn run_one(command: std::process::Command, most: Option<Duration>) -> Result<Option<End>> {
    let begin = Instant::now();
    let mut local = Local::start(command, false)?;
    while !local.ended()? {
        if most.is_some_and(|m| begin.elapsed() > m) {
            // Dropping it ends the command, here and there.
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let code = local.end()?;
    Ok(Some(End { code, output: text(&local, code), time: begin.elapsed() }))
}

/// The other PC, if it can help with this project now.
fn helper(home: &Home, dir: &Path) -> Result<String> {
    usync_app::ensure_running(home)?;
    let plan = usync_app::ask_running(home, &json!({ "do": "check_plan", "dir": dir }), Duration::from_secs(60)).context("UltraSync does not answer")??;
    let plan: Plan = serde_json::from_value(plan)?;
    let name = plan.helper.context("the other PC is off or busy")?;
    ensure!(!plan.installing, "{name} is still installing the packages of this project");
    Ok(name)
}

/// `words` go to Playwright, for example names of files. True if everything is fine.
pub fn run(home: &Home, dir: &Path, words: &[String]) -> Result<bool> {
    let begin = Instant::now();
    let (all, words) = (crate::command_line(words), crate::command_line(&options(words)));
    ensure!(dir.join("node_modules/.bin/playwright.cmd").is_file(), "this project has no Playwright");
    let list = run_one(shell(dir, &format!("npx playwright test --list {all}")), None)?.context("no list")?;
    if list.code != 0 {
        bail!("Playwright cannot list the tests:\n{}", list.output.trim());
    }
    let store = home.path().join("browser.json");
    let mut known: BTreeMap<String, Project> = read_json(&store).ok().flatten().unwrap_or_default();
    let place = dir.to_string_lossy().to_lowercase();
    let mut past = known.remove(&place).unwrap_or_default();
    let list = listed(&list.output);
    ensure!(!list.is_empty(), "there are no browser tests");
    let guess = |(name, tests): &(String, u64)| {
        let f = past.files.get(name).cloned().unwrap_or_default();
        let or = |a: u64, b: u64| [a, b, tests * UNKNOWN].into_iter().find(|ms| *ms > 0).unwrap_or(UNKNOWN);
        (name.clone(), File { here: or(f.here, f.there), there: or(f.there, f.here), ..f })
    };
    let files: Files = list.iter().map(guess).collect();
    let order: Vec<String> = list.into_iter().map(|f| f.0).collect();
    let (here, there, proven, name) = match helper(home, dir) {
        // Someone who wants only some of them gets them as they are.
        Ok(name) if !all.is_empty() || order.len() == 1 => (vec![], order.clone(), true, name),
        Ok(name) => {
            let (here, there, proven) = past.divide(&order, &files);
            (here, there, proven, name)
        }
        Err(e) => {
            eprintln!("usync: only this PC, {e:#}");
            (order.clone(), vec![], true, String::new())
        }
    };
    let line = |files: &[String]| format!("npx playwright test --reporter=list {words} {}", files.iter().map(|f| pattern(f)).collect::<Vec<_>>().join(" "));
    let on_this = |files: &[String]| run_one(shell(dir, &line(files)), None)?.context("no end");
    let on_other = || -> Result<Option<End>> {
        // Quick if the browser is already there.
        let all = format!("if not exist node_modules\\.bin\\playwright.cmd (exit {NO_PACKAGES}) else npx playwright install chromium --only-shell >nul && {}", line(&there));
        let mut c = usync_core::job::command(std::env::current_exe()?);
        c.arg("--home").arg(home.path()).arg("run").arg("--dir").arg(dir).arg("--").arg(all).stdin(Stdio::null());
        let usual: u64 = there.iter().map(|f| files[f].there).sum();
        run_one(c, Some(DOWNLOAD + Duration::from_millis(usual * 3)))
    };
    println!("{} files here{}", here.len(), if there.is_empty() { String::new() } else { format!(", {} on {name}", there.len()) });
    let (mine, theirs) = std::thread::scope(|s| {
        let other = s.spawn(|| if there.is_empty() { Ok(None) } else { on_other() });
        let mine = if here.is_empty() { Ok(None) } else { on_this(&here).map(Some) };
        (mine, other.join().expect("a thread has failed"))
    });
    let mine = mine?;
    let say = |fine: bool, n: usize, place: &str, time: Duration| println!("{} {n} files ({place}, {:.0} s)", if fine { "ok     " } else { "FAILED " }, time.as_secs_f64());
    let mut note = |seen: &BTreeMap<String, Seen>, there: bool| {
        for (name, s) in seen.iter().filter(|(_, s)| !s.failed) {
            let f = past.files.entry(name.clone()).or_default();
            *if there { &mut f.there } else { &mut f.here } = s.ms;
        }
    };

    // Files that somebody has to try again, and why this PC has failed for good.
    let mut again = BTreeSet::new();
    let mut bad: Vec<&End> = vec![];
    if let Some(e) = &mine {
        say(e.code == 0, here.len(), "here", e.time);
        let seen = read(&e.output, &here);
        note(&seen, false);
        if e.code != 0 {
            let failed: Vec<_> = here.iter().filter(|f| seen.get(*f).is_none_or(|s| s.failed)).cloned().collect();
            if proven || failed.is_empty() {
                bad.push(e);
            } else {
                again.extend(failed);
            }
        }
    }
    if !there.is_empty() {
        let output = theirs.as_ref().ok().and_then(|t| t.as_ref());
        let seen = output.map(|e| read(&e.output, &there)).unwrap_or_default();
        note(&seen, true);
        match (&theirs, output) {
            (_, Some(e)) if e.code == 0 && there.iter().all(|f| seen.contains_key(f)) => say(true, there.len(), &name, e.time),
            (r, output) => {
                let why = match (r, output) {
                    (Err(e), _) => format!("{e:#}"),
                    (_, None) => "it takes too long".into(),
                    (_, Some(e)) if e.code == NO_PACKAGES => "it does not have the packages of this project yet".into(),
                    (_, Some(e)) if seen.is_empty() => e.output.trim().lines().last().unwrap_or("no output").to_string(),
                    _ => "something failed there".into(),
                };
                eprintln!("usync: {name} has no good result: {why}");
                again.extend(there.iter().filter(|f| seen.get(*f).is_none_or(|s| s.failed)).cloned());
                if again.is_empty() {
                    again.extend(there.iter().cloned());
                }
            }
        }
    }
    let first_try = again.is_empty() && bad.is_empty();
    let mut last = None;
    if !again.is_empty() && bad.is_empty() {
        // In a proven division it is enough to have those before it in the same part.
        let part = with_earlier(if proven { &there } else { &order }, &again);
        eprintln!("usync: running {} files here to be sure: {}", part.len(), part.join(", "));
        let e = on_this(&part)?;
        say(e.code == 0, part.len(), "here, again", e.time);
        let seen = read(&e.output, &part);
        note(&seen, false);
        let fine: Vec<_> = again.iter().filter(|f| seen.get(*f).is_some_and(|s| !s.failed)).collect();
        // Node itself sometimes breaks down, which says nothing about the files.
        let broke = [mine.as_ref(), theirs.as_ref().ok().and_then(|t| t.as_ref())].into_iter().flatten().any(|e| e.output.contains("worker process exited unexpectedly"));
        if !proven && !fine.is_empty() && !broke && theirs.as_ref().is_ok_and(|t| t.is_some()) {
            eprintln!("usync: these need others before them, so the next division is another one: {}", fine.iter().map(|f| f.as_str()).collect::<Vec<_>>().join(", "));
            past.wrong += 1;
            for f in fine {
                let part = if here.contains(f) { &here } else { &there };
                let absent = order.iter().take_while(|o| *o != f).filter(|o| !part.contains(o)).cloned();
                past.files.entry(f.clone()).or_default().needs.extend(absent);
            }
        }
        last = Some(e);
    }
    bad.extend(last.iter().filter(|e| e.code != 0));

    if all.is_empty() {
        past.files.retain(|f, _| order.contains(f));
        if !here.is_empty() && !there.is_empty() && first_try {
            past.good = Some((here, there));
        }
    }
    while known.len() >= MAX {
        known.pop_first();
    }
    known.insert(place, past);
    if let Err(e) = write_json(&store, &known) {
        eprintln!("{e:#}");
    }
    for e in &bad {
        println!("\n{}", e.output.trim());
    }
    let total = begin.elapsed().as_secs_f64();
    println!("\n{}, {total:.0} s", if bad.is_empty() { format!("All tests in {} files are fine", order.len()) } else { "Some browser tests failed".into() });
    Ok(bad.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "Running 3 tests using 1 worker\n\n  ✓  1 [chromium] › e2e\\01-a.spec.ts:4:1 › it works (well) (3.6s)\n  ok 2 [chromium] › e2e\\01-a.spec.ts:10:1 › more › and more (412ms)\n  \u{1b}[31mx  3 [chromium] › e2e\\sub\\b.spec.ts:1:1 › slow (1.5m)\u{1b}[0m\n  -  4 [chromium] › e2e\\c.spec.ts:1:1 › left out\n\n  1) [chromium] › e2e\\sub\\b.spec.ts:1:1 › slow \n  1 failed\n";

    #[test]
    fn output_of_playwright_is_understood() {
        let list = "Listing tests:\n  [chromium] › 01-a.spec.ts:4:1 › it works\n  [chromium] › 01-a.spec.ts:10:1 › more › and more\n  [firefox] › sub\\b.spec.ts:1:1 › slow\nTotal: 3 tests in 2 files\n";
        let files = listed(list);
        assert_eq!(files, [("01-a.spec.ts".into(), 2), ("sub/b.spec.ts".into(), 1)]);
        let seen = read(OUT, &files.into_iter().map(|f| f.0).collect::<Vec<_>>());
        assert_eq!(seen["01-a.spec.ts"], Seen { ms: 4012, failed: false });
        assert_eq!((seen["sub/b.spec.ts"].ms, seen["sub/b.spec.ts"].failed, seen.len()), (90_000, true, 2));
        let words = |l: &str| l.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(options(&words("e2e/05 -c x.config.ts --grep=a login --workers 2")), words("-c x.config.ts --grep=a --workers 2"));
        assert_eq!(pattern("sub/b.spec.ts"), "[\\\\/]sub.b.spec.ts$");
    }

    #[test]
    fn both_are_done_at_about_the_same_time() {
        let t = |here, there| File { here, there, ..Default::default() };
        let files = Files::from([("a".into(), t(150, 140)), ("b".into(), t(120, 110)), ("c".into(), t(30, 25)), ("d".into(), t(30, 25)), ("e".into(), t(9, 9))]);
        let (here, there) = share(&files);
        let sum = |l: &[String], f: fn(&File) -> u64| l.iter().map(|n| f(&files[n])).sum::<u64>();
        assert_eq!(here.len() + there.len(), 5);
        assert!(sum(&here, |t| t.here).abs_diff(sum(&there, |t| t.there)) < 40);
        // A PC that is much slower gets less.
        let slow: Files = files.iter().map(|(n, t)| (n.clone(), File { there: t.here * 10, ..t.clone() })).collect();
        assert!(share(&slow).1.len() <= 1);
        // Those that need each other stay together, also over a third one.
        let mut files = files;
        files.get_mut("e").unwrap().needs = BTreeSet::from(["a".into(), "gone".into()]);
        files.get_mut("d").unwrap().needs = BTreeSet::from(["e".into()]);
        let (here, there) = share(&files);
        let has = |l: &[String]| ["a", "d", "e"].iter().filter(|n| l.iter().any(|x| x == *n)).count();
        assert!(here.len() + there.len() == 5 && [has(&here), has(&there)].contains(&3), "{here:?} {there:?}");
    }

    #[test]
    fn a_division_that_was_fine_stays() {
        let names = |l: &str| l.split(' ').filter(|w| !w.is_empty()).map(String::from).collect::<Vec<_>>();
        let order = names("a b c d");
        let files: Files = order.iter().map(|n| (n.clone(), File { here: 10, there: 10, ..Default::default() })).collect();
        let mut p = Project::default();
        let (here, there, proven) = p.divide(&order, &files);
        assert_eq!((here.len(), there.len(), proven), (2, 2, false));
        p.good = Some((names("d a"), names("b c")));
        assert_eq!(p.divide(&order, &files), (names("a d"), names("b c"), true));
        // Another file, and nobody knows any more whether it is a good one.
        p.good = Some((names("d a"), names("b")));
        assert!(!p.divide(&order, &files).2);
        p.wrong = WRONG;
        assert_eq!(p.divide(&order, &files), (vec![], order.clone(), true));
        // A failure counts only with everything that runs before it.
        assert_eq!(with_earlier(&order, &BTreeSet::from(["c".into(), "b".into()])), names("a b c"));
    }
}

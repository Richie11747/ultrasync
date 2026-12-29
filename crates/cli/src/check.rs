//! `usync check`: all checks of a project on both PCs at once. Most of it is known
//! to the running UltraSync: what belongs to the project, how long it takes on each
//! PC, and what the other one has already done ahead. See `usync_app::ahead`.
use crate::stand_in::{Local, OFF, PATIENCE};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    os::windows::process::CommandExt,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};
use usync_app::{
    checks::{self, Kind},
    Plan, Said, Unit, Want,
};
use usync_core::Home;

/// Milliseconds that a check probably takes about which nothing is known yet.
const GUESS: u64 = 10_000;

/// One command that runs here.
#[derive(Clone, Debug, PartialEq)]
struct Here {
    unit: usize,
    line: String,
}

/// Who does what.
#[derive(Debug, Default, PartialEq)]
struct Share {
    here: Vec<Here>,
    /// With the number of the unit.
    there: Vec<(usize, String)>,
}

/// The tests are cut into so many parts, of which the other PC runs one. It is busy
/// with `looks` milliseconds of other checks, two of them at a time.
fn parts(here: u64, there: u64, looks: u64) -> usize {
    let (here, there) = (if here == 0 { GUESS } else { here }, if there == 0 { GUESS } else { there });
    let time = |n: u64| if n == 1 { here } else { (here * (n - 1) / n).max(looks / 2 + there * 11 / 10 / n) };
    (1..=4).min_by_key(|n| time(*n)).unwrap_or(1) as usize
}

/// `helper` tells whether another PC can help.
fn share(units: &[Unit], helper: bool) -> Share {
    let mut s = Share::default();
    let looks = units.iter().filter(|u| u.kind == Kind::Looks && u.trusted && u.said.is_none()).map(|u| if u.there == 0 { GUESS } else { u.there }).sum();
    for (unit, u) in units.iter().enumerate().filter(|(_, u)| u.said.is_none()) {
        let whole = |s: &mut Share| s.here.push(Here { unit, line: u.line.clone() });
        match (helper, u.kind, u.trusted) {
            (false, ..) => whole(&mut s),
            (true, Kind::Other, _) | (true, Kind::Looks, true) => s.there.push((unit, u.line.clone())),
            (true, Kind::Tests, true) => match parts(u.here, u.there, looks) {
                1 => whole(&mut s),
                n => {
                    s.here.extend((1..n).map(|i| Here { unit, line: checks::part(&u.line, i, n) }));
                    s.there.push((unit, checks::part(&u.line, n, n)));
                }
            },
            // Both PCs do it, to see whether they say the same.
            (true, _, false) => {
                whole(&mut s);
                s.there.push((unit, u.line.clone()));
            }
        }
    }
    s
}

/// How one command has ended.
struct End {
    unit: usize,
    line: String,
    code: i32,
    output: String,
    ms: u64,
    place: String,
}

fn run_here(dir: &Path, h: &Here) -> Result<(End, Option<Value>)> {
    let begin = Instant::now();
    let mut c = usync_core::job::command("cmd.exe");
    // Our stand-in for npm must not ask the other PC once more.
    c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{}\"", h.line)).current_dir(dir).env(OFF, "1").stdin(std::process::Stdio::null());
    let mut local = Local::start(c, false)?;
    let code = local.end()?;
    let said = local.said(code);
    let output = said.as_ref().map_or("(too much output)".into(), |s| s["output"].as_str().unwrap_or_default().to_string());
    Ok((End { unit: h.unit, line: h.line.clone(), code, output, ms: begin.elapsed().as_millis() as u64, place: "here".into() }, said))
}

/// True if everything is fine.
pub fn run(home: &Home, dir: &Path) -> Result<bool> {
    let begin = Instant::now();
    let ask = |what: &str, more: Value, patience| -> Result<Value> {
        let mut request = json!({ "do": what, "dir": dir });
        request.as_object_mut().context("no request")?.extend(more.as_object().cloned().unwrap_or_default());
        usync_app::ask_running(home, &request, patience).context("UltraSync does not answer")?
    };
    let plan = usync_app::ensure_running(home).and_then(|()| Ok(serde_json::from_value::<Plan>(ask("check_plan", json!({}), Duration::from_secs(60))?)?));
    let plan = plan.unwrap_or_else(|e| {
        eprintln!("usync: only this PC, {e:#}");
        let unit = |line: String| Some(Unit { kind: checks::kind_of_line(dir, &line)?, line, here: 0, there: 0, trusted: false, said: None });
        Plan { key: String::new(), helper: None, installing: false, units: checks::offered(dir).into_iter().filter_map(unit).collect() }
    });
    let Plan { key, helper, installing, units } = plan;
    if let Some(name) = helper.as_ref().filter(|_| installing) {
        eprintln!("usync: {name} is still installing the packages of this project, so everything runs here");
    }
    let helper = helper.filter(|_| !installing);
    ensure!(!units.is_empty(), "there are no checks in the package.json of this folder that UltraSync knows");
    let mut share = share(&units, helper.is_some());
    let name = helper.unwrap_or_default();
    if !share.there.is_empty() {
        let wants: Vec<Want> = share.there.iter().map(|(i, line)| Want { line: line.clone(), whole: units[*i].line.clone(), kind: units[*i].kind }).collect();
        if let Err(e) = ask("check_now", json!({ "key": key, "wants": wants }), Duration::from_secs(10)) {
            eprintln!("usync: only this PC, {e:#}");
            let there = std::mem::take(&mut share.there).into_iter().map(|(unit, line)| Here { unit, line });
            let missing: Vec<_> = there.filter(|h| !share.here.contains(h)).collect();
            share.here.extend(missing);
        }
    }

    let ends = Mutex::new(vec![]);
    let end = |e: End| {
        println!("{} {} ({}, {:.1} s)", if e.code == 0 { "ok     " } else { "FAILED " }, e.line, e.place, e.ms as f64 / 1000.0);
        ends.lock().unwrap().push(e);
    };
    let done = |unit: &Unit, here: Option<Value>, ready: bool| {
        let waited = begin.elapsed().as_millis() as u64;
        let _ = ask("check_done", json!({ "line": unit.line, "key": key, "here": here, "waited": waited, "ready": ready, "rough": true }), Duration::from_secs(5));
    };
    for (i, u) in units.iter().enumerate() {
        if let Some(Said { code, output, .. }) = &u.said {
            end(End { unit: i, line: u.line.clone(), code: *code, output: output.clone(), ms: 0, place: format!("{name}, ahead") });
            done(u, None, true);
        }
    }
    let queue: Mutex<VecDeque<Here>> = Mutex::new(share.here.iter().cloned().collect());
    // Most checks use one or two threads, but the tests all of them.
    let workers = (std::thread::available_parallelism().map_or(1, |n| n.get()) / 4).clamp(1, 3);
    let work = || -> Result<()> {
        loop {
            let one = queue.lock().unwrap().pop_front();
            let Some(h) = one else { return Ok(()) };
            let (e, said) = run_here(dir, &h)?;
            let unit = &units[h.unit];
            if h.line == unit.line && !name.is_empty() && unit.kind != Kind::Other {
                done(unit, said, false);
            }
            end(e);
        }
    };
    let wait = |(unit, line): &(usize, String)| -> Result<()> {
        let u = &units[*unit];
        // Compared in the background. What counts is what this PC says.
        if !u.trusted && u.kind != Kind::Other {
            return Ok(());
        }
        let said = ask("check_wait", json!({ "line": line, "key": key }), PATIENCE).and_then(|v| Ok(serde_json::from_value::<Said>(v)?));
        match said {
            // Failed tests may only mean that it is slower.
            Ok(s) if s.code == 0 || u.kind != Kind::Tests => {
                end(End { unit: *unit, line: line.clone(), code: s.code, output: s.output, ms: s.ms, place: name.clone() });
                if u.kind != Kind::Other {
                    done(u, None, false);
                }
                return Ok(());
            }
            Ok(_) => eprintln!("usync: {line} failed on {name}, running it here to be sure"),
            Err(e) => eprintln!("usync: {name} has no answer to {line}, running it here: {e:#}"),
        }
        end(run_here(dir, &Here { unit: *unit, line: line.clone() })?.0);
        Ok(())
    };
    std::thread::scope(|s| {
        let mut all: Vec<_> = (0..workers).map(|_| s.spawn(work)).collect();
        all.extend(share.there.iter().map(|w| s.spawn(move || wait(w))));
        all.into_iter().try_for_each(|t| t.join().expect("a thread has failed"))
    })?;

    let mut ends = ends.into_inner().unwrap();
    ends.sort_by_key(|e| e.unit);
    let failed: Vec<&End> = ends.iter().filter(|e| e.code != 0).collect();
    for e in &failed {
        println!("\n--- {} ({}), exit code {}\n{}", e.line, e.place, e.code, e.output.trim());
    }
    let total = begin.elapsed().as_secs_f64();
    match failed.len() {
        0 => println!("\nAll {} checks are fine, {total:.1} s", units.len()),
        n => println!("\n{n} of them failed: {}. {total:.1} s", failed.iter().map(|e| e.line.as_str()).collect::<Vec<_>>().join(", ")),
    }
    Ok(failed.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(line: &str, kind: Kind, trusted: bool, here: u64, there: u64) -> Unit {
        Unit { line: line.into(), kind, here, there, trusted, said: None }
    }

    #[test]
    fn work_goes_to_both_pcs() {
        let mut units = vec![
            unit("npm run typecheck", Kind::Looks, true, 18_000, 5_600),
            unit("npm run lint", Kind::Looks, true, 25_000, 12_100),
            unit("npm test", Kind::Tests, true, 27_000, 28_000),
        ];
        let s = share(&units, true);
        assert_eq!(s.here.iter().map(|h| h.line.as_str()).collect::<Vec<_>>(), ["npm test -- --shard=1/3", "npm test -- --shard=2/3"]);
        assert_eq!(s.there.iter().map(|t| t.1.as_str()).collect::<Vec<_>>(), ["npm run typecheck", "npm run lint", "npm test -- --shard=3/3"]);
        // Nothing is asked of a PC that is not there.
        let alone = share(&units, false);
        assert!(alone.there.is_empty() && alone.here.len() == 3);
        // What is not proven yet runs on both, whole.
        units[2].trusted = false;
        let s = share(&units, true);
        assert_eq!(s.here, [Here { unit: 2, line: "npm test".into() }]);
        assert_eq!(s.there[2], (2, "npm test".into()));
        // What is ready runs nowhere, and a build only there.
        units[2].said = Some(Said { code: 0, output: String::new(), ms: 1 });
        units.push(unit("npm run build", Kind::Other, false, 0, 0));
        let s = share(&units, true);
        assert!(s.here.is_empty() && s.there.len() == 3);
    }

    #[test]
    fn quick_tests_stay_whole_beside_long_checks() {
        assert_eq!(parts(3_000, 5_000, 20_000), 1);
        assert_eq!(parts(20_000, 20_000, 0), 2);
        assert_eq!(parts(27_000, 28_000, 17_700), 3);
    }
}

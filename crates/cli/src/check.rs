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

/// Who does what, by the numbers of the units.
#[derive(Debug, Default, PartialEq)]
struct Share {
    here: Vec<usize>,
    there: Vec<usize>,
}

/// `helper` tells whether another PC can help, and `playing` whether it should do
/// everything it can, because someone plays here.
fn share(units: &[Unit], helper: bool, playing: bool) -> Share {
    let mut s = Share::default();
    for (i, u) in units.iter().enumerate().filter(|(_, u)| u.said.is_none()) {
        // Tests need the most processors, and more of them are here. What is not proven
        // yet runs on both PCs, to see whether they say the same.
        let tests = u.kind == Kind::Tests && !(playing && u.trusted);
        if !helper || tests || u.kind == Kind::Looks && !u.trusted {
            s.here.push(i);
        }
        if helper && !(tests && u.trusted) {
            s.there.push(i);
        }
    }
    s
}

/// How one command has ended.
struct End {
    unit: usize,
    code: i32,
    output: String,
    ms: u64,
    place: String,
}

fn run_here(dir: &Path, unit: usize, u: &Unit) -> Result<(End, Option<Value>)> {
    let begin = Instant::now();
    let mut c = usync_core::job::command("cmd.exe");
    // Our stand-in for npm must not ask the other PC once more.
    c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{}\"", u.line)).current_dir(dir).env(OFF, "1").stdin(std::process::Stdio::null());
    if u.kind != Kind::Looks {
        // Tests then do not wait for someone to press a key.
        c.env("CI", "true");
    }
    let mut local = Local::start(c, false)?;
    let code = local.end()?;
    let said = local.said(code);
    let output = said.as_ref().map_or("(too much output)".into(), |s| s["output"].as_str().unwrap_or_default().to_string());
    Ok((End { unit, code, output, ms: begin.elapsed().as_millis() as u64, place: "here".into() }, said))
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
        Plan { key: String::new(), helper: None, installing: false, playing: false, units: checks::offered(dir).into_iter().filter_map(unit).collect() }
    });
    let Plan { key, helper, installing, playing, units } = plan;
    if let Some(name) = helper.as_ref().filter(|_| installing) {
        eprintln!("usync: {name} is still installing the packages of this project, so everything runs here");
    }
    let helper = helper.filter(|_| !installing);
    ensure!(!units.is_empty(), "there are no checks in the package.json of this folder that UltraSync knows");
    let mut share = share(&units, helper.is_some(), playing);
    let name = helper.unwrap_or_default();
    if !share.there.is_empty() {
        let wants: Vec<Want> = share.there.iter().map(|i| Want { line: units[*i].line.clone(), kind: units[*i].kind }).collect();
        if let Err(e) = ask("check_now", json!({ "key": key, "wants": wants }), Duration::from_secs(10)) {
            eprintln!("usync: only this PC, {e:#}");
            let missing = std::mem::take(&mut share.there).into_iter().filter(|i| !share.here.contains(i)).collect::<Vec<_>>();
            share.here.extend(missing);
        }
    }

    let ends = Mutex::new(vec![]);
    let end = |e: End| {
        println!("{} {} ({}, {:.1} s)", if e.code == 0 { "ok     " } else { "FAILED " }, units[e.unit].line, e.place, e.ms as f64 / 1000.0);
        ends.lock().unwrap().push(e);
    };
    let done = |unit: &Unit, here: Option<Value>, ready: bool| {
        let waited = begin.elapsed().as_millis() as u64;
        let _ = ask("check_done", json!({ "line": unit.line, "key": key, "here": here, "waited": waited, "ready": ready, "rough": true }), Duration::from_secs(5));
    };
    for (i, u) in units.iter().enumerate() {
        if let Some(Said { code, output, .. }) = &u.said {
            end(End { unit: i, code: *code, output: output.clone(), ms: 0, place: format!("{name}, ahead") });
            done(u, None, true);
        }
    }
    // A build replaces files that others look at, so it runs here after them.
    let (later, first): (Vec<usize>, Vec<usize>) = share.here.iter().partition(|i| units[**i].kind == Kind::Other);
    let (queue, later) = (Mutex::new(VecDeque::from(first)), Mutex::new(later));
    // Most checks use one or two threads, but the tests all of them.
    let workers = (std::thread::available_parallelism().map_or(1, |n| n.get()) / 4).clamp(1, 3);
    let work = || -> Result<()> {
        loop {
            let one = queue.lock().unwrap().pop_front();
            let Some(i) = one else { return Ok(()) };
            let unit = &units[i];
            let (e, said) = run_here(dir, i, unit)?;
            if !name.is_empty() {
                done(unit, said, false);
            }
            end(e);
        }
    };
    let wait = |i: usize| -> Result<()> {
        let u = &units[i];
        let line = &u.line;
        // Compared in the background. What counts is what this PC says.
        if !u.trusted && u.kind != Kind::Other {
            return Ok(());
        }
        let said = ask("check_wait", json!({ "line": line, "key": key }), PATIENCE).and_then(|v| Ok(serde_json::from_value::<Said>(v)?));
        match said {
            Ok(s) => {
                end(End { unit: i, code: s.code, output: s.output, ms: s.ms, place: name.clone() });
                if u.kind != Kind::Other {
                    done(u, None, false);
                }
                return Ok(());
            }
            Err(e) => eprintln!("usync: {name} has no answer to {line}, running it here: {e:#}"),
        }
        if u.kind == Kind::Other {
            later.lock().unwrap().push(i);
        } else {
            end(run_here(dir, i, u)?.0);
        }
        Ok(())
    };
    std::thread::scope(|s| {
        let mut all: Vec<_> = (0..workers).map(|_| s.spawn(work)).collect();
        all.extend(share.there.iter().map(|i| s.spawn(move || wait(*i))));
        all.into_iter().try_for_each(|t| t.join().expect("a thread has failed"))
    })?;
    for i in later.into_inner().unwrap() {
        end(run_here(dir, i, &units[i])?.0);
    }

    let mut ends = ends.into_inner().unwrap();
    ends.sort_by_key(|e| e.unit);
    let failed: Vec<&End> = ends.iter().filter(|e| e.code != 0).collect();
    for e in &failed {
        println!("\n--- {} ({}), exit code {}\n{}", units[e.unit].line, e.place, e.code, e.output.trim());
    }
    let total = begin.elapsed().as_secs_f64();
    match failed.len() {
        0 => println!("\nAll {} checks are fine, {total:.1} s", units.len()),
        n => println!("\n{n} of them failed: {}. {total:.1} s", failed.iter().map(|e| units[e.unit].line.as_str()).collect::<Vec<_>>().join(", ")),
    }
    Ok(failed.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(line: &str, kind: Kind, trusted: bool) -> Unit {
        Unit { line: line.into(), kind, here: 0, there: 0, trusted, said: None }
    }

    #[test]
    fn work_goes_to_both_pcs() {
        let mut units = vec![unit("npm run typecheck", Kind::Looks, true), unit("npm run lint", Kind::Looks, true), unit("npm test", Kind::Tests, true)];
        assert_eq!(share(&units, true, false), Share { here: vec![2], there: vec![0, 1] });
        // A game needs this PC.
        assert_eq!(share(&units, true, true), Share { here: vec![], there: vec![0, 1, 2] });
        // Nothing is asked of a PC that is not there.
        assert_eq!(share(&units, false, true), Share { here: vec![0, 1, 2], there: vec![] });
        // What is not proven yet runs on both.
        (units[1].trusted, units[2].trusted) = (false, false);
        for playing in [false, true] {
            assert_eq!(share(&units, true, playing), Share { here: vec![1, 2], there: vec![0, 1, 2] });
        }
        // What is ready runs nowhere, and a build only there.
        units[2].said = Some(Said { code: 0, output: String::new(), ms: 1 });
        units.push(unit("npm run build", Kind::Other, false));
        assert_eq!(share(&units, true, false), Share { here: vec![1], there: vec![0, 1, 3] });
    }
}

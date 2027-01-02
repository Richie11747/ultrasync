//! Checks of one project on two real UltraSync programs: the stand-in for npm and
//! `usync check`.
use common::Pc;
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path, process::{Command, Output, Stdio}, time::{Duration, Instant}};

mod common;

/// Stands in for programs from the internet. It fails if `broken-<name>` exists, and
/// on the other PC also if `slow-there` does. With `long-there` its tests take a minute.
/// With `many` there are enough tests for two PCs, and the second half has the mistake.
const TOOL: &str = r#"#!/usr/bin/env node
const fs = require("fs"), name = __filename.includes("vitest") ? "vitest" : __filename.includes("eslint") ? "eslint" : "tsc";
const there = process.cwd().includes("workspaces");
const many = fs.existsSync("many"), half = process.argv.find((a) => a.startsWith("--shard="));
const bad = (fs.existsSync("broken-" + name) && !half?.includes("1/2")) || (name === "vitest" && there && fs.existsSync("slow-there"));
if (name === "eslint" && there && fs.existsSync("writes")) fs.writeFileSync("report.txt", String(Date.now()));
setTimeout(() => {
  const files = many && !half ? 8 : 4;
  if (name === "vitest") console.log(` Test Files  ${bad ? `1 failed | ${files - 1}` : files} passed (${files})\n      Tests  8 passed (8)`);
  console.log(`${name} ${bad ? "is wrong" : "is fine"}, ${there ? "there" : "here"}`);
  process.exit(bad ? 1 : 0);
}, name === "vitest" ? (there && fs.existsSync("long-there") ? 60000 : many ? (half ? 3000 : 7000) : bad ? 1000 : 3000) : 300);
"#;

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn project(dir: &Path) {
    for name in ["tsc", "eslint", "vitest"] {
        let tool = dir.join("tools").join(name);
        fs::create_dir_all(&tool).unwrap();
        // Compared by their words, and "there" is not among those that count.
        let code = if name == "vitest" { TOOL.into() } else { TOOL.replace(", ${there ? \"there\" : \"here\"}", "") };
        fs::write(tool.join("x.js"), code).unwrap();
        fs::write(tool.join("package.json"), json!({ "name": name, "version": "1.0.0", "bin": { name: "x.js" } }).to_string()).unwrap();
    }
    let about = json!({
        "name": "p", "version": "1.0.0",
        "scripts": { "typecheck": "tsc --noEmit", "lint": "eslint", "test": "vitest run", "build": "node build.js", "postinstall": "node slow-install.js" },
        "devDependencies": { "tsc": "file:tools/tsc", "eslint": "file:tools/eslint", "vitest": "file:tools/vitest" },
    });
    fs::write(dir.join("package.json"), about.to_string()).unwrap();
    // Counts the installations, and takes longer than people leave their files alone.
    let list = dir.with_file_name("installed.txt");
    let slow = format!("require('fs').appendFileSync({}, 'x'); setTimeout(() => {{}}, process.cwd().includes('workspaces') ? 9000 : 0)", json!(list));
    fs::write(dir.join("slow-install.js"), slow).unwrap();
    // Fails on the other PC if `slow-there` exists.
    fs::write(dir.join("build.js"), "setTimeout(() => process.exit(process.cwd().includes('workspaces') && require('fs').existsSync('slow-there') ? 5 : 0), 6000)").unwrap();
    let out = Command::new("cmd.exe").args(["/d", "/c", "npm install --offline --no-audit --no-fund"]).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
}

fn known(laptop: &Pc, line: &str) -> Value {
    let s = laptop.ask(json!({ "do": "state" })).unwrap();
    s["checks"].as_array().unwrap().iter().find(|k| k["line"] == line).cloned().unwrap_or_default()
}

fn until(what: &str, f: impl Fn() -> bool) {
    let begin = Instant::now();
    while !f() {
        assert!(begin.elapsed() < Duration::from_secs(60), "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn checks_run_on_both_pcs() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let p = dir.join("project");
    fs::create_dir(&p).unwrap();
    fs::create_dir(dir.join("claude")).unwrap();
    project(&p);
    let (mut laptop, mut desktop) = (Pc::new(dir, "laptop", 47970), Pc::new(dir, "desktop", 47980));
    laptop.home.save_peer(desktop.peer()).unwrap();
    desktop.home.save_peer(laptop.peer()).unwrap();
    laptop.start();
    desktop.start();
    laptop.until("the link", |s| s["peers"][0]["online"] == true && s["peers"][0]["stats"]["helper"] == true);

    let check = || Command::new(env!("CARGO_BIN_EXE_usync")).arg("--home").arg(laptop.home.path()).arg("check").current_dir(&p).output().unwrap();
    // Packages are installed there once, although files change all the time.
    assert!(check().status.success());
    let installed = || fs::read_to_string(dir.join("installed.txt")).unwrap().len();
    until("the installation", || installed() == 2);
    for i in 0..10 {
        fs::write(p.join("a.ts"), format!("while it installs {i}")).unwrap();
        std::thread::sleep(Duration::from_secs(1));
    }
    let out = text(&check());
    assert!(out.contains("still installing") || out.contains("All 3"), "{out}");
    until("the first comparison", || known(&laptop, "npm run typecheck")["there"].as_u64() > Some(0) || !text(&check()).contains("All 3"));
    assert_eq!(installed(), 2);
    laptop.ask(json!({ "do": "checks_forget" })).unwrap();

    // Until both PCs have said the same twice, everything runs here too.
    for round in 1..=2u32 {
        let out = check();
        assert!(out.status.success() && !text(&out).contains("desktop"), "{}", text(&out));
        for line in ["npm run typecheck", "npm run lint", "npm run test"] {
            until(line, || known(&laptop, line)["same"].as_u64() >= Some(round.into()));
        }
        // Something else than the last time, so that nothing is ready.
        fs::write(p.join("a.ts"), round.to_string()).unwrap();
    }
    let out = check();
    let said = text(&out);
    assert!(out.status.success() && said.contains("All 3 checks are fine"), "{said}");
    assert!(said.contains("npm run typecheck (desktop") && said.contains("npm run lint (desktop"), "{said}");
    assert!(!said.contains("npm run build"), "nobody asked for a build: {said}");

    // Mistakes are found, wherever the check ran. Tests that fail there run here again.
    fs::write(p.join("broken-tsc"), "").unwrap();
    fs::write(p.join("slow-there"), "").unwrap();
    let out = check();
    let said = text(&out);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("tsc is wrong") && said.contains("1 of them failed: npm run typecheck."), "{said}");
    fs::remove_file(p.join("broken-tsc")).unwrap();
    fs::remove_file(p.join("slow-there")).unwrap();

    // The stand-in, as Claude Code calls it.
    laptop.ask(json!({ "do": "set_claude", "on": true })).unwrap();
    let npm = |words: &[&str]| {
        let out = Command::new(laptop.home.path().join("bin/npm.exe")).args(words).current_dir(&p).output().unwrap();
        (out.status.code(), text(&out))
    };
    // After a difference, both PCs have to say the same twice again.
    let trust_again = || {
        for i in 0..6 {
            let before = known(&laptop, "npm run test")["same"].as_u64();
            if before >= Some(2) {
                return;
            }
            fs::write(p.join("a.ts"), format!("again {i}")).unwrap();
            npm(&["run", "test"]);
            until("a comparison", || known(&laptop, "npm run test")["same"].as_u64() > before);
        }
    };
    trust_again();
    // Tests that fail there do not count, although that PC is the first one to end.
    fs::write(p.join("slow-there"), "").unwrap();
    let (code, said) = npm(&["test"]);
    assert!(code == Some(0) && said.contains("is fine, here"), "{said}");
    // Before the next run, in which both PCs may agree again.
    until("the difference", || known(&laptop, "npm run test")["same"] == 0);
    fs::write(p.join("broken-vitest"), "").unwrap();
    let (code, said) = npm(&["run", "test"]);
    assert!(code == Some(1) && said.contains("is wrong, here"), "{said}");
    fs::remove_file(p.join("slow-there")).unwrap();
    fs::remove_file(p.join("broken-vitest")).unwrap();
    trust_again();
    // Nobody asks, and it is ready anyway.
    fs::write(p.join("a.ts"), "ahead").unwrap();
    std::thread::sleep(Duration::from_secs(25));
    let begin = Instant::now();
    let (code, said) = npm(&["run", "typecheck"]);
    assert!(code == Some(0) && said.contains("exactly these files ahead"), "{said}");
    let (code, said) = npm(&["run", "test"]);
    assert!(code == Some(0) && said.contains("exactly these files ahead"), "{said}");
    assert!(begin.elapsed() < Duration::from_secs(3), "{:?}", begin.elapsed());

    // Whoever changes files and tests them at once leaves no time for that, so each PC
    // takes a half. What fails there runs here again.
    laptop.ask(json!({ "do": "checks_forget" })).unwrap();
    fs::write(p.join("many"), "").unwrap();
    for i in 1..=2u32 {
        fs::write(p.join("a.ts"), format!("many {i}")).unwrap();
        npm(&["run", "test"]);
        until("a comparison of many", || known(&laptop, "npm run test")["same"].as_u64() >= Some(i.into()));
    }
    let halves = |change: &str| {
        fs::write(p.join("a.ts"), change).unwrap();
        let begin = Instant::now();
        let (code, said) = npm(&["test"]);
        assert!(said.contains("in two halves"), "{said}");
        (code, said, begin.elapsed())
    };
    let (code, said, time) = halves("halves");
    assert!(code == Some(0) && said.contains("is fine, here") && said.contains("is fine, there") && said.contains(" Test Files  8 passed (8)\n      Tests  16 passed (16)"), "{said}");
    assert!(time < Duration::from_millis(6500), "{time:?}");
    fs::write(p.join("slow-there"), "").unwrap();
    let (code, said, _) = halves("a good half fails there");
    assert!(code == Some(0) && !said.contains("there\n") && said.contains("running it here"), "{said}");
    fs::remove_file(p.join("slow-there")).unwrap();
    fs::write(p.join("broken-vitest"), "").unwrap();
    let (code, said, _) = halves("a half is wrong");
    assert!(code == Some(1) && said.contains(" Test Files  7 passed | 1 failed (8)"), "{said}");
    fs::remove_file(p.join("broken-vitest")).unwrap();
    fs::remove_file(p.join("many")).unwrap();
    assert!(!known(&laptop, "npm run test").is_null());
    let lines = |s: Value| s["checks"].as_array().unwrap().iter().map(|k| k["line"].to_string()).collect::<Vec<_>>().join(" ");
    assert!(!lines(laptop.ask(json!({ "do": "state" })).unwrap()).contains("shard"), "a half is not a check of its own");

    // Before Claude Code stops, it hears once about what was fine before.
    let news = |more: Value| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_usync"));
        let mut c = c.arg("--home").arg(laptop.home.path()).arg("news").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut input = json!({ "cwd": p.join("tools"), "hook_event_name": "Stop" });
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        c.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    for i in 1..=2u32 {
        fs::write(p.join("a.ts"), format!("news {i}")).unwrap();
        npm(&["run", "typecheck"]);
        until("a comparison of types", || known(&laptop, "npm run typecheck")["same"].as_u64() >= Some(i.into()));
    }
    assert_eq!(news(json!({})), "", "everything is fine");
    fs::write(p.join("broken-tsc"), "").unwrap();
    assert_eq!(news(json!({ "stop_hook_active": true })), "");
    let said: Value = serde_json::from_str(&news(json!({}))).unwrap();
    assert!(said["decision"] == "block" && said["reason"].as_str().unwrap().contains("tsc is wrong"), "{said}");
    assert_eq!(news(json!({})), "", "only once");
    fs::remove_file(p.join("broken-tsc")).unwrap();
    assert_eq!(news(json!({ "cwd": dir })), "", "not a project");

    // Work ahead makes way at once for what someone wants, from the terminal and the window.
    fs::write(p.join("long-there"), "").unwrap();
    for i in 0..2 {
        fs::write(p.join("a.ts"), format!("busy {i}")).unwrap();
        std::thread::sleep(Duration::from_secs(9));
        let begin = Instant::now();
        let out = Command::new(env!("CARGO_BIN_EXE_usync")).arg("--home").arg(laptop.home.path()).args(["run", "--", "echo mine"]).current_dir(&p).output().unwrap();
        assert!(out.status.success() && text(&out).contains("mine"), "{}", text(&out));
        assert!(begin.elapsed() < Duration::from_secs(8), "{:?}", begin.elapsed());
        fs::write(p.join("a.ts"), format!("busy again {i}")).unwrap();
        std::thread::sleep(Duration::from_secs(9));
        let id = laptop.ask(json!({ "do": "run", "dir": p, "command": "echo mine too" })).unwrap();
        let task = |s: &Value| s["tasks"].as_array().unwrap().iter().find(|t| t["id"] == id).cloned().unwrap_or_default();
        laptop.until("the task", |s| !task(s)["ended"].is_null());
        assert_eq!(task(&laptop.ask(json!({ "do": "state" })).unwrap())["code"], 0);
    }
    fs::remove_file(p.join("long-there")).unwrap();

    // One that suddenly changes files is found among the others, which stay trusted.
    fs::write(p.join("writes"), "").unwrap();
    let out = check();
    assert!(out.status.success(), "{}", text(&out));
    until("the one that writes", || known(&laptop, "npm run lint")["different"] == 3);
    std::thread::sleep(Duration::from_secs(5));
    assert!(["npm run typecheck", "npm run test"].iter().all(|l| known(&laptop, l)["different"].as_u64() < Some(3)));
    fs::remove_file(p.join("writes")).unwrap();

    // A build that takes longer than the looks at the project, and nothing else.
    laptop.ask(json!({ "do": "checks_forget" })).unwrap();
    laptop.ask(json!({ "do": "review_add", "dir": p })).unwrap();
    laptop.ask(json!({ "do": "review_set", "dir": p, "auto": false, "backup": false, "steps": [{ "line": "npm run build", "on": true }] })).unwrap();
    let out = check();
    assert!(out.status.success() && text(&out).contains("npm run build (desktop"), "{}", text(&out));
    fs::write(p.join("slow-there"), "").unwrap();
    let out = check();
    assert!(out.status.success() && text(&out).contains("npm run build (here"), "{}", text(&out));
    laptop.ask(json!({ "do": "review_remove", "dir": p })).unwrap();

    // Without the other PC everything runs here.
    desktop.kill();
    laptop.until("the end of the link", |s| s["peers"][0]["online"] == false);
    let out = check();
    assert!(out.status.success() && !text(&out).contains("desktop"), "{}", text(&out));

    // It starts UltraSync if necessary, which must not hold on to the output.
    laptop.kill();
    let mut c = Command::new(env!("CARGO_BIN_EXE_usync"));
    c.arg("--home").arg(laptop.home.path()).arg("check").current_dir(&p).env("CLAUDE_CONFIG_DIR", dir.join("claude"));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(c.output().unwrap()));
    let out = rx.recv_timeout(Duration::from_secs(60));
    let _ = usync_app::ask_running(&laptop.home, &json!({ "do": "quit" }), Duration::from_secs(10));
    let out = out.expect("somebody still holds the output");
    assert!(out.status.success() && text(&out).contains("All 3"), "{}", text(&out));
}

#[test]
fn a_game_sends_the_work_to_the_other_pc() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let p = dir.join("project");
    fs::create_dir(&p).unwrap();
    project(&p);
    let (mut laptop, mut desktop) = (Pc::new(dir, "laptop", 48030), Pc::new(dir, "desktop", 48040));
    laptop.home.save_peer(desktop.peer()).unwrap();
    desktop.home.save_peer(laptop.peer()).unwrap();
    laptop.start();
    desktop.start();
    laptop.until("the link", |s| s["peers"][0]["online"] == true && s["peers"][0]["stats"]["helper"] == true);
    let usync = |words: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_usync")).arg("--home").arg(laptop.home.path()).args(words).current_dir(&p).output().unwrap();
        (out.status.code(), text(&out))
    };
    let lines = ["npm run typecheck", "npm run lint", "npm run test"];
    for i in 0..30 {
        if lines.iter().all(|l| known(&laptop, l)["same"].as_u64() >= Some(2)) {
            break;
        }
        assert!(i < 29, "they never agree");
        fs::write(p.join("a.ts"), format!("trust {i}")).unwrap();
        assert_eq!(usync(&["check"]).0, Some(0));
        std::thread::sleep(Duration::from_secs(5));
    }
    let where_it_runs = ["run", "--auto", "--", "node -p process.cwd()"];
    fs::write(p.join("a.ts"), "no game").unwrap();
    let (code, said) = usync(&["check"]);
    assert!(code == Some(0) && said.contains("npm run test (here"), "{said}");

    laptop.ask(json!({ "do": "set_games", "on": true })).unwrap();
    laptop.until("the game", |s| s["me"]["playing"] == true);
    fs::write(p.join("a.ts"), "a game").unwrap();
    let (code, said) = usync(&["check"]);
    assert!(code == Some(0) && lines.iter().all(|l| said.contains(&format!("{l} (desktop"))), "{said}");
    let (code, said) = usync(&where_it_runs);
    assert!(code == Some(0) && said.contains("someone plays here") && said.contains("workspaces"), "{said}");
    let taken = laptop.ask(json!({ "do": "state" })).unwrap()["me"]["taken"].clone();
    assert!(taken["count"] == 4 && taken["ms"].as_u64() > Some(0), "three checks and a command: {taken}");
    // Claude Code hears about it.
    let (code, said) = usync(&["playing"]);
    assert!(code == Some(0) && said.contains("usync run --auto"), "{said}");
    // Once it is logged in there, it can go on there and leave this PC to the game.
    let there = laptop.ask(json!({ "do": "state" })).unwrap()["peers"][0]["id"].clone();
    laptop.ask(json!({ "do": "login", "peer": there, "token": format!("sk-ant-oat01-{}", "x".repeat(60)) })).unwrap();
    laptop.until("the login", |s| s["peers"][0]["stats"]["claude"] == true);
    let (_, said) = usync(&["playing"]);
    assert!(said.contains("usync run --auto") && said.contains("usync handoff"), "{said}");
    // What only this PC has stays here.
    let tools = dir.join("only-here");
    fs::create_dir(&tools).unwrap();
    fs::write(tools.join("onlyhere.cmd"), "@cd").unwrap();
    let path = format!("{};{}", tools.display(), std::env::var("PATH").unwrap());
    let out = Command::new(env!("CARGO_BIN_EXE_usync")).arg("--home").arg(laptop.home.path()).args(["run", "--auto", "--", "onlyhere"]).current_dir(&p).env("PATH", path).output().unwrap();
    let said = text(&out);
    assert!(out.status.success() && said.contains("desktop has no onlyhere, running here") && !said.contains("workspaces"), "{said}");
    // A slower PC may fail for no reason, so this one still has the last word.
    fs::write(p.join("slow-there"), "").unwrap();
    let (code, said) = usync(&["check"]);
    assert!(code == Some(0) && said.contains("npm run test (here"), "{said}");
    fs::remove_file(p.join("slow-there")).unwrap();
    // Without the other PC everything still works.
    desktop.kill();
    laptop.until("the end of the link", |s| s["peers"][0]["online"] == false);
    let (code, said) = usync(&where_it_runs);
    assert!(code == Some(0) && !said.contains("workspaces"), "{said}");
    laptop.ask(json!({ "do": "set_games", "on": false })).unwrap();
    laptop.until("the end of the game", |s| s["me"]["playing"] == false);
    assert_eq!(usync(&["playing"]), (Some(0), String::new()));
}

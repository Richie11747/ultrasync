//! Checks of one project on two real UltraSync programs: the stand-in for npm and
//! `usync check`.
use common::Pc;
use serde_json::{json, Value};
use std::{fs, path::Path, process::{Command, Output}, time::{Duration, Instant}};

mod common;

/// Stands in for programs from the internet. It fails if `broken-<name>` exists, and
/// on the other PC also if `slow-there` does. With `long-there` its tests take a minute.
const TOOL: &str = r#"#!/usr/bin/env node
const fs = require("fs"), name = __filename.includes("vitest") ? "vitest" : __filename.includes("eslint") ? "eslint" : "tsc";
const there = process.cwd().includes("workspaces");
const bad = fs.existsSync("broken-" + name) || (name === "vitest" && there && fs.existsSync("slow-there"));
if (name === "eslint" && there && fs.existsSync("writes")) fs.writeFileSync("report.txt", String(Date.now()));
setTimeout(() => {
  if (name === "vitest") console.log(` Test Files  ${bad ? "1 failed | 3" : 4} passed (4)\n      Tests  8 passed (8)`);
  console.log(`${name} ${bad ? "is wrong" : "is fine"}, ${there ? "there" : "here"}`);
  process.exit(bad ? 1 : 0);
}, name === "vitest" ? (there && fs.existsSync("long-there") ? 60000 : bad ? 1000 : 3000) : 300);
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
    fs::write(p.join("broken-vitest"), "").unwrap();
    let (code, said) = npm(&["run", "test"]);
    assert!(code == Some(1) && said.contains("is wrong, here"), "{said}");
    fs::remove_file(p.join("slow-there")).unwrap();
    fs::remove_file(p.join("broken-vitest")).unwrap();
    until("the difference", || known(&laptop, "npm run test")["same"] == 0);
    trust_again();
    // Nobody asks, and it is ready anyway.
    fs::write(p.join("a.ts"), "ahead").unwrap();
    std::thread::sleep(Duration::from_secs(14));
    let begin = Instant::now();
    let (code, said) = npm(&["run", "typecheck"]);
    assert!(code == Some(0) && said.contains("exactly these files ahead"), "{said}");
    let (code, said) = npm(&["run", "test"]);
    assert!(code == Some(0) && said.contains("exactly these files ahead"), "{said}");
    assert!(begin.elapsed() < Duration::from_secs(3), "{:?}", begin.elapsed());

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

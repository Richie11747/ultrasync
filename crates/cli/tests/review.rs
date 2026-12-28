//! Two real UltraSync programs on one PC: one looks after a project of the other.
use common::{git, Pc};
use serde_json::{json, Value};
use std::{fs, path::Path, time::{Duration, Instant}};

mod common;

fn view(s: &Value) -> &Value {
    &s["review"][0]
}

fn codes(s: &Value) -> Vec<Option<i64>> {
    view(s)["checked"]["steps"].as_array().into_iter().flatten().map(|s| s["code"].as_i64()).collect()
}

/// Everything in a folder, to see that nothing has changed.
fn everything(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = vec![];
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
            if e.is_dir() { todo.push(e) } else { out.push((e.to_string_lossy().into_owned(), fs::read(&e).unwrap())) }
        }
    }
    out.sort();
    out
}

#[test]
fn a_project_is_checked_repaired_and_backed_up() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["config", "user.name", "Someone"]);
    git(&project, &["config", "user.email", "someone@example.invalid"]);
    let scripts = json!({ "name": "p", "version": "1.0.0", "scripts": {
        "dev": "node -e \"setInterval(() => {}, 1000)\"",
        "lint": "node -e \"require('fs').writeFileSync('lint-report.txt', 'x'); console.log('lint', process.env.CI)\"",
        "test": "node test.js",
        "build": "node -e \"console.log('built')\"",
    } });
    fs::write(project.join("package.json"), scripts.to_string()).unwrap();
    fs::write(project.join("test.js"), "console.log('one is wrong'); process.exit(3)").unwrap();
    fs::write(project.join(".gitignore"), ".env\n").unwrap();
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-qm", "first"]);
    git(&project, &["branch", "only-here"]);
    fs::write(project.join(".env"), "PASSWORD=1").unwrap();
    let before = everything(&project);

    fs::write(dir.join("fake.cjs"), include_str!("../../jobs/tests/fake-claude.cjs")).unwrap();
    fs::write(dir.join("fake.cmd"), "@node \"%~dp0fake.cjs\" %*\r\n").unwrap();
    fs::write(dir.join("1.js"), "keep(); fs.writeFileSync('test.js', 'process.exit(0)\\n'); done('Repaired.')").unwrap();

    let (mut laptop, mut desktop) = (Pc::new(dir, "laptop", 47930), Pc::new(dir, "desktop", 47940));
    laptop.home.save_peer(desktop.peer()).unwrap();
    desktop.home.save_peer(laptop.peer()).unwrap();
    laptop.start();
    desktop.start();
    laptop.until("the link", |s| s["peers"][0]["online"] == true);
    assert!(laptop.ask(json!({ "do": "review_add", "dir": dir.join("nothing") })).is_err());
    laptop.ask(json!({ "do": "review_add", "dir": project })).unwrap();
    assert!(laptop.ask(json!({ "do": "review_add", "dir": project })).is_err());
    let s = laptop.ask(json!({ "do": "state" })).unwrap();
    let steps = json!([{ "line": "npm run lint", "on": true }, { "line": "npm run test", "on": true }, { "line": "npm run build", "on": true }]);
    assert_eq!(view(&s)["steps"], steps);

    // Nobody asks for it. One step that fails does not stop the others.
    let s = laptop.until("the first check", |s| !view(s)["checked"].is_null());
    assert_eq!(codes(&s), [Some(0), Some(0), Some(3), Some(0)], "{:#}", view(&s));
    assert_eq!((&view(&s)["checked"]["old"], &view(&s)["checked"]["left_out"]), (&json!(false), &json!([".env"])));
    assert_eq!(s["tasks"], json!([]), "it is not among the tasks of people");
    let said = |step: u32| laptop.ask(json!({ "do": "review_output", "dir": project, "step": step })).unwrap().to_string();
    assert!(said(1).contains("lint true") && said(2).contains("one is wrong") && said(3).contains("built"));
    assert!(before == everything(&project), "the check changed the project");
    // The same files are not checked again.
    let at = view(&s)["checked"]["at"].clone();
    std::thread::sleep(Duration::from_secs(5));
    let s = laptop.ask(json!({ "do": "state" })).unwrap();
    assert_eq!((&view(&s)["checked"]["at"], &view(&s)["running"]), (&at, &json!(null)));

    // The copy can be opened with git alone. It is taken there like any folder.
    let bundle = dir.join("laptop.backups").join("project.bundle");
    let s = laptop.until("the backup", |s| !view(s)["backed"].is_null());
    assert_eq!(view(&s)["backup_error"], json!(null));
    git(dir, &["clone", "-q", bundle.to_str().unwrap(), "back"]);
    assert!(git(&dir.join("back"), &["branch", "-r"]).contains("origin/only-here"));
    let offer = desktop.until("the offer", |s| s["offers"][0]["id"].is_string())["offers"][0]["id"].clone();
    let there = dir.join("copies");
    fs::create_dir(&there).unwrap();
    desktop.ask(json!({ "do": "offer_accept", "id": offer, "path": there })).unwrap();
    laptop.until("the backup there", |s| view(s)["backed"]["there"] == true);
    assert!(fs::read(there.join("project.bundle")).unwrap() == fs::read(&bundle).unwrap());

    // Claude repairs it, and only when asked.
    assert!(!dir.join("call-1").exists());
    let id = laptop.ask(json!({ "do": "review_fix", "dir": project })).unwrap();
    let s = laptop.until("the repair", |s| !common::task(s, &id)["shift"]["back"].is_null());
    let branch = common::task(&s, &id)["shift"]["back"]["branches"][0].clone();
    assert_eq!(git(&project, &["show", &format!("{}:test.js", branch.as_str().unwrap())]), "process.exit(0)");
    let call = fs::read_to_string(dir.join("call-1")).unwrap();
    assert!(call.contains("one is wrong") && call.contains("npm run test") && !call.contains("lint true"), "{call}");
    laptop.ask(json!({ "do": "shift_adopt", "id": id })).unwrap();
    laptop.until("a good check", |s| codes(s) == [Some(0); 4] && view(s)["checked"]["old"] == false);

    // This PC is closed in the middle, and the result still comes.
    fs::write(project.join("test.js"), "setTimeout(() => console.log('slow'), 6000)").unwrap();
    laptop.until("a check that goes on alone", |s| view(s)["running"]["handed"] == true);
    laptop.kill();
    std::thread::sleep(Duration::from_secs(8));
    laptop.start();
    let s = laptop.until("its result", |s| view(s)["running"].is_null() && view(s)["checked"]["old"] == false);
    assert_eq!(codes(&s), [Some(0); 4]);
    assert!(laptop.ask(json!({ "do": "review_output", "dir": project, "step": 2 })).unwrap().to_string().contains("slow"));

    // A command of the user goes first, and the check comes back later.
    fs::write(project.join("test.js"), "setTimeout(() => console.log('again'), 8000)").unwrap();
    laptop.until("another check", |s| view(s)["running"]["handed"] == true);
    std::thread::sleep(Duration::from_secs(2));
    let begin = Instant::now();
    let command = laptop.ask(json!({ "do": "run", "dir": project, "command": "echo mine" })).unwrap();
    laptop.until("the command", |s| common::task(s, &command)["state"] == "done");
    assert!(begin.elapsed() < Duration::from_secs(7), "the command had to wait");
    laptop.until("the check after it", |s| view(s)["running"].is_null() && view(s)["checked"]["old"] == false && view(s)["error"].is_null());
    assert!(!project.join("lint-report.txt").exists(), "a file of the check came with the command");

    laptop.ask(json!({ "do": "review_set", "dir": project, "auto": false, "backup": false, "steps": [{ "line": "echo only this", "on": true }] })).unwrap();
    laptop.ask(json!({ "do": "review_check", "dir": project })).unwrap();
    let s = laptop.until("a check on request", |s| codes(s).len() == 2);
    assert_eq!(codes(&s), [Some(0), Some(0)]);
    laptop.ask(json!({ "do": "review_remove", "dir": project })).unwrap();
    assert_eq!(laptop.ask(json!({ "do": "state" })).unwrap()["review"], json!([]));

    // Another project of the same name does not replace the copy that stayed, and
    // the first one finds its own again.
    let kept = fs::read(&bundle).unwrap();
    let namesake = dir.join("elsewhere").join("project");
    fs::create_dir_all(&namesake).unwrap();
    git(&namesake, &["init", "-q", "-b", "main"]);
    fs::write(namesake.join("a.txt"), "x").unwrap();
    git(&namesake, &["add", "-A"]);
    git(&namesake, &["-c", "user.name=x", "-c", "user.email=x@example.invalid", "commit", "-qm", "another"]);
    for (dir, file) in [(&namesake, "project-2.bundle"), (&project, "project.bundle")] {
        laptop.ask(json!({ "do": "review_add", "dir": dir })).unwrap();
        laptop.until("its backup", |s| !view(s)["backed"].is_null());
        let saved: Value = serde_json::from_slice(&fs::read(laptop.home.path().join("review.json")).unwrap()).unwrap();
        assert_eq!(saved[0]["file"], file);
        if dir == &namesake {
            assert!(kept == fs::read(&bundle).unwrap(), "the copy of the first project was replaced");
        }
        laptop.ask(json!({ "do": "review_remove", "dir": dir })).unwrap();
    }

    // A password in git stops the backup, until someone allows it.
    let open = dir.join("open");
    fs::create_dir(&open).unwrap();
    git(&open, &["init", "-q", "-b", "main"]);
    fs::write(open.join(".env"), "PASSWORD=1").unwrap();
    git(&open, &["add", "-A"]);
    git(&open, &["-c", "user.name=x", "-c", "user.email=x@example.invalid", "commit", "-qm", "first"]);
    laptop.ask(json!({ "do": "review_add", "dir": open })).unwrap();
    let last = |s: &Value| s["review"].as_array().unwrap().last().unwrap().clone();
    let s = laptop.until("the refusal", |s| last(s)["backup_error"].is_string());
    assert!(last(&s)["backup_error"].as_str().unwrap().contains("SECRET_IN_GIT: .env"), "{s:#}");
    laptop.ask(json!({ "do": "secrets", "dir": open, "allow": true })).unwrap();
    let s = laptop.until("the allowed backup", |s| !last(s)["backed"].is_null());
    assert_eq!(last(&s)["backup_error"], json!(null));
}

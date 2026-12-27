//! Two real UltraSync programs on one PC: work is handed over, both are killed
//! in the middle, and the result still arrives.
use common::{git, task, Pc};
use serde_json::json;
use std::{
    fs,
    time::{Duration, Instant},
};

mod common;

#[test]
fn work_goes_on_while_both_pcs_come_and_go() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    let project = dir.join("project");
    fs::create_dir(&project).unwrap();
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["config", "user.name", "Someone"]);
    git(&project, &["config", "user.email", "someone@example.invalid"]);
    fs::write(project.join("a.txt"), "a1\n").unwrap();
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-qm", "first"]);
    fs::write(project.join("a.txt"), "unfinished\n").unwrap();

    fs::write(dir.join("fake.cjs"), include_str!("../../jobs/tests/fake-claude.cjs")).unwrap();
    fs::write(dir.join("fake.cmd"), "@node \"%~dp0fake.cjs\" %*\r\n").unwrap();
    let does = |n: u32, code: &str| fs::write(dir.join(format!("{n}.js")), code).unwrap();
    does(1, "keep(); fs.writeFileSync('b.txt', 'b\\n'); text('I am at work'); setInterval(() => {}, 1000)");
    does(2, "keep(); fs.writeFileSync('a.txt', 'finished\\n'); text('nearly'); setTimeout(() => done('All done. Decide about X.'), 3000)");
    does(3, "keep(); text('second'); done('Nothing to change.')");

    let (mut laptop, mut desktop) = (Pc::new(dir, "laptop", 47910), Pc::new(dir, "desktop", 47920));
    laptop.home.save_peer(desktop.peer()).unwrap();
    desktop.home.save_peer(laptop.peer()).unwrap();
    laptop.start();
    desktop.start();
    let first = laptop.ask(json!({ "do": "handoff", "dir": project, "prompt": "Finish it\nand more", "title": "" })).unwrap();
    // It waits for its turn behind the first one.
    let second = laptop.ask(json!({ "do": "handoff", "dir": project, "prompt": "Look at it" })).unwrap();
    laptop.until("the first words", |s| task(s, &first)["shift"]["answers"] == true && task(s, &second)["handed"] == true);
    let s = laptop.ask(json!({ "do": "state" })).unwrap();
    assert_eq!(task(&s, &first)["line"], "Finish it");
    assert_eq!((&task(&s, &second)["shift"]["answers"], &task(&s, &second)["last"]), (&json!(false), &json!("")));
    assert!(laptop.ask(json!({ "do": "shift_adopt", "id": first })).is_err());
    // A command does not wait for the shift, which would take all night.
    let command = laptop.ask(json!({ "do": "run", "dir": project, "command": "echo meanwhile" })).unwrap();
    let s = laptop.until("a command beside the shift", |s| task(s, &command)["state"] == "done");
    assert_eq!((&task(&s, &first)["state"], &task(&s, &second)["last"]), (&json!("running"), &json!("")));

    // The laptop is closed, then the desktop loses power and starts again.
    laptop.kill();
    desktop.kill();
    std::thread::sleep(Duration::from_millis(500));
    desktop.start();
    let begin = Instant::now();
    while !dir.join("call-2").exists() {
        assert!(begin.elapsed() < Duration::from_secs(60), "the work did not go on by itself");
        std::thread::sleep(Duration::from_millis(100));
    }
    // What is edited in the meantime must stay.
    fs::write(project.join("c.txt"), "morning\n").unwrap();
    laptop.start();
    let s = laptop.until("both results", |s| [&first, &second].iter().all(|id| !task(s, id)["shift"]["back"].is_null()));
    let back = &task(&s, &first)["shift"]["back"];
    assert_eq!(back["report"]["said"], "All done. Decide about X.");
    let branch = back["branches"][0].as_str().unwrap();
    assert_eq!(git(&project, &["show", &format!("{branch}:a.txt")]), "finished");
    assert_eq!(git(&project, &["show", &format!("{branch}:b.txt")]), "b");
    assert_eq!(git(&project, &["status", "--porcelain"]), "M a.txt\n?? c.txt");
    assert_eq!(task(&s, &second)["shift"]["back"]["branches"], json!([]));

    // The result stays in the list, also after another start.
    laptop.kill();
    laptop.start();
    let changes = laptop.ask(json!({ "do": "shift_changes", "id": first })).unwrap();
    assert!(changes.as_str().unwrap().contains("+finished"));
    laptop.ask(json!({ "do": "shift_adopt", "id": first })).unwrap();
    assert_eq!(fs::read_to_string(project.join("a.txt")).unwrap().trim(), "finished");
    assert_eq!(fs::read_to_string(project.join("c.txt")).unwrap(), "morning\n");
    assert_eq!(task(&laptop.ask(json!({ "do": "state" })).unwrap(), &first)["shift"]["adopted"], true);
    laptop.ask(json!({ "do": "shift_discard", "id": first })).unwrap();
    assert_eq!(git(&project, &["branch", "--format=%(refname:short)"]), "main");
    // Nothing of the project or the session is left on the other PC, only its copy for the next time.
    let left: Vec<_> = fs::read_dir(desktop.home.path().join("workspaces")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.join("files").exists() && !p.join("files/a.txt").exists()).collect();
    assert!(left.is_empty(), "{left:?}");
}

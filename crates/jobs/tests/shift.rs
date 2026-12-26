//! A whole shift on one PC, with a small script in place of Claude Code.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use usync_jobs::shift::{self, Ended, Request};

const FAKE: &str = include_str!("fake-claude.cjs");

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().into()
}

struct Case {
    d: tempfile::TempDir,
    request: Request,
    n: std::cell::Cell<u32>,
}

impl Case {
    fn new() -> Self {
        let d = tempfile::tempdir().unwrap();
        let project = d.path().join("project");
        fs::create_dir(&project).unwrap();
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["config", "user.name", "Someone"]);
        git(&project, &["config", "user.email", "someone@example.invalid"]);
        fs::write(project.join("a.txt"), "a1\n").unwrap();
        git(&project, &["add", "-A"]);
        git(&project, &["commit", "-qm", "first"]);
        fs::write(project.join("a.txt"), "a2\n").unwrap();
        let session = d.path().join("claude/projects/here/11111111-1111-4111-8111-111111111111.jsonl");
        fs::create_dir_all(session.parent().unwrap()).unwrap();
        fs::write(&session, "{\"old\":1}\n{\"half").unwrap();
        fs::write(d.path().join("fake.cjs"), FAKE).unwrap();
        fs::write(d.path().join("fake.cmd"), "@node \"%~dp0fake.cjs\" %*\r\n").unwrap();
        std::env::set_var("USYNC_CLAUDE", d.path().join("fake.cmd"));
        std::env::set_var("CLAUDE_CONFIG_DIR", d.path().join("claude"));
        std::env::set_var("CLAUDE_CODE_SESSION_ID", "of the program that runs this test");
        std::env::set_var("USYNC_LANG", "en");
        let request = Request { dir: project, session: Some(session), title: "Night (test)".into(), prompt: "Finish it.".into(), ..Default::default() };
        Self { d, request, n: Default::default() }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.d.path().join(name)
    }

    fn does(&self, code: &str) {
        self.n.set(self.n.get() + 1);
        fs::write(self.path(&format!("{}.js", self.n.get())), code).unwrap();
    }

    fn call(&self, n: u32) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.path(&format!("call-{n}"))).unwrap()).unwrap()
    }

    /// An empty folder for the next shift.
    fn parcel(&self) -> PathBuf {
        let p = self.path("parcel");
        let _ = fs::remove_dir_all(&p);
        fs::create_dir(&p).unwrap();
        p
    }
}

// One test, because the variables above belong to the whole process.
#[tokio::test(flavor = "multi_thread")]
async fn a_shift_survives_what_can_happen_at_night() {
    let c = Case::new();
    let parcel = c.parcel();
    let order = shift::pack(&parcel, "me", &c.request).unwrap();
    assert!(order.branch.starts_with("usync/") && order.branch.ends_with("-night-test"), "{}", order.branch);

    // First no internet, then the PC restarts in the middle, then it is done.
    c.does("done('connection reset', true)");
    c.does("keep(); fs.writeFileSync('b.txt', 'b\\n'); fs.writeFileSync(path.join(here, 'busy'), ''); setInterval(() => {}, 1000)");
    c.does("keep(); fs.writeFileSync('c.txt', 'c\\n'); require('child_process').execSync('git add c.txt && git commit -qm night'); done('All done.')");
    let copies = c.path("copies");
    let (p, k) = (parcel.clone(), copies.clone());
    let first = tokio::spawn(async move { shift::work(&p, &k, |l| println!("{l}")).await.map(|_| ()) });
    let begin = std::time::Instant::now();
    while !c.path("busy").exists() {
        assert!(begin.elapsed() < Duration::from_secs(60), "the second start did not come");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    assert_eq!(shift::work(&parcel, &copies, |_| {}).await.unwrap(), Ended::Done);

    let (one, two, three) = (c.call(1), c.call(2), c.call(3));
    for call in [&one, &two] {
        let args: Vec<_> = call["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
        assert!(args.contains(&"--fork-session") && args.contains(&order.session.as_str()), "{args:?}");
        assert!(call["input"].as_str().unwrap().contains("Finish it."));
        assert!(!call["input"].as_str().unwrap().contains("{there}"));
        assert_eq!(call["leaked"].as_array().unwrap().len(), 0);
    }
    let args = three["args"].to_string();
    assert!(!args.contains("--fork-session") && args.contains("--resume"), "{args}");
    assert!(three["input"].as_str().unwrap().contains("interrupted"));
    assert_eq!(fs::read_to_string(parcel.join("session.jsonl")).unwrap(), "{\"old\":1}\n");
    // Starting once more after the end changes nothing.
    assert_eq!(shift::work(&parcel, &copies, |_| panic!("nothing to do")).await.unwrap(), Ended::Done);

    let back = shift::bring(&parcel, &c.request).unwrap();
    assert_eq!((back.report.said.as_str(), back.report.outcome.commits, back.report.outcome.uncommitted), ("All done.", 2, true));
    let project = &c.request.dir;
    let branch = &back.branches[0];
    assert_eq!(git(project, &["show", &format!("{branch}:c.txt")]), "c");
    assert_eq!(git(project, &["show", &format!("{branch}:b.txt")]), "b");
    assert_eq!(git(project, &["status", "--porcelain"]), "M a.txt");
    assert!(c.path("claude/projects/here").join(format!("{}.jsonl", back.session.unwrap())).exists());

    // The next evening: a new session, stopped early with something unfinished.
    let parcel = c.parcel();
    c.does("keep(); fs.writeFileSync('d.txt', 'd\\n'); text('busy'); setInterval(() => {}, 1000)");
    let request = Request { session: None, title: "Another".into(), ..c.request.clone() };
    shift::pack(&parcel, "me", &request).unwrap();
    let stop = parcel.clone();
    let tell = move |l: &str| {
        if l == "busy" {
            shift::stop(&stop).unwrap()
        }
    };
    assert_eq!(shift::work(&parcel, &copies, tell).await.unwrap(), Ended::Stopped);
    assert!(!c.call(4)["args"].to_string().contains("--resume"));
    let back = shift::bring(&parcel, &request).unwrap();
    assert_eq!(git(project, &["show", &format!("{}:d.txt", back.branches[0])]), "d");
    // Both evenings used the same copy, so installed packages would still be there.
    assert_eq!(fs::read_dir(&copies).unwrap().count(), 1);

    // Without a login there is no point in trying again.
    let parcel = c.parcel();
    c.does("done('Invalid API key · Please run /login', true)");
    shift::pack(&parcel, "me", &request).unwrap();
    assert_eq!(shift::work(&parcel, &copies, |_| {}).await.unwrap(), Ended::Failed);
    let back = shift::bring(&parcel, &request).unwrap();
    assert!(back.branches.is_empty() && back.report.error.unwrap().contains("CLAUDE_LOGIN"));

    // Claude Code may start in a mode in which everything would be refused.
    let parcel = c.parcel();
    c.does("say({ type: 'system', subtype: 'init', permissionMode: 'default' }); setInterval(() => {}, 1000)");
    shift::pack(&parcel, "me", &request).unwrap();
    assert_eq!(shift::work(&parcel, &copies, |_| {}).await.unwrap(), Ended::Failed);
    assert_eq!(shift::bring(&parcel, &request).unwrap().report.error.unwrap(), "CLAUDE_NO_AUTO");
}

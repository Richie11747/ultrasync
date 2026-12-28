//! A git project on its way to the other PC and back.
//!
//! It leaves as a bundle with its history and everything unfinished. The index,
//! branches and objects of the project stay as they are: what is new lives in a
//! temporary folder. The work comes back as a new branch, so it cannot collide
//! with anything that was edited here in the meantime.
use crate::project::secret;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The only branch in a bundle on its way there.
const OUT: &str = "refs/heads/work";
/// Commits that nobody wrote by hand.
const US: [&str; 4] = ["-c", "user.name=UltraSync", "-c", "user.email=ultrasync@localhost"];

/// Runs git, optionally with something on its input, and returns its output.
fn run(dir: &Path, env: &[(&str, &Path)], args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut c: Command = usync_core::job::command("git");
    // Set when we are started from a git hook, and then they mean another project.
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR", "GIT_PREFIX"] {
        c.env_remove(v);
    }
    c.current_dir(dir)
        // Without optional locks, even reading would rewrite the index.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(env.iter().copied())
        .args(["-c", "core.fsmonitor=false", "-c", "core.longpaths=true", "-c", "commit.gpgsign=false", "-c", "gc.auto=0"])
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().context("GIT_MISSING: git does not start")?;
    if let (Some(data), Some(mut pipe)) = (input, child.stdin.take()) {
        use std::io::Write;
        pipe.write_all(data)?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!("git {}: {}", args.iter().find(|a| !a.starts_with('-') && !a.contains('=')).unwrap_or(&""), why.trim());
    }
    Ok(out.stdout)
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(run(dir, &[], args, None)?)?.trim().to_string())
}

/// Paths from output with `-z`.
fn paths(out: &[u8]) -> Vec<String> {
    out.split(|b| *b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect()
}

/// What left, and where it belongs when it comes back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Top folder of the project.
    pub root: PathBuf,
    /// The folder in it that was asked for, with forward slashes. Empty for the top.
    pub inside: String,
    /// The last commit here, which the way back builds on.
    pub base: Option<String>,
    /// What was sent: the last commit, or one more with everything unfinished.
    pub commit: String,
    /// Name and address for commits on the other PC.
    pub author: (String, String),
    /// New files that look like passwords or keys and stay here.
    pub left_out: Vec<String>,
}

impl Snapshot {
    /// Whether there was anything unfinished.
    pub fn unfinished(&self) -> bool {
        self.base.as_ref() != Some(&self.commit)
    }
}

/// The top folder of the project that contains `dir`.
pub fn root(dir: &Path) -> Result<PathBuf> {
    let top = git(dir, &["rev-parse", "--path-format=absolute", "--show-toplevel"]);
    Ok(PathBuf::from(top.context("NOT_GIT: this folder is not a git project")?))
}

fn slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Everything unfinished in a project as a commit, without a change in it.
struct Aside {
    /// The last commit itself if nothing is unfinished.
    commit: String,
    tree: String,
    left_out: Vec<String>,
    /// A repository of its own that sees all commits, also the new one.
    carrier: PathBuf,
}

fn set_aside(root: &Path, own: &Path, common: &Path, base: Option<&str>, tmp: &Path, secrets_allowed: bool) -> Result<Aside> {
    let (index, objects) = (tmp.join("index"), tmp.join("objects"));
    fs::create_dir(&objects)?;
    if own.join("index").exists() {
        // It knows sizes and times, so only changed files are read again.
        fs::copy(own.join("index"), &index)?;
    }
    let theirs = common.join("objects");
    let env = [("GIT_INDEX_FILE", index.as_path()), ("GIT_OBJECT_DIRECTORY", &objects), ("GIT_ALTERNATE_OBJECT_DIRECTORIES", &theirs)];
    let aside = |args: &[&str], input: Option<&[u8]>| run(root, &env, args, input);
    aside(&["add", "--all"], None)?;
    let new = match base {
        Some(b) => aside(&["diff-index", "--cached", "--name-only", "--diff-filter=A", "-z", b], None)?,
        None => aside(&["ls-files", "-z"], None)?,
    };
    let left_out: Vec<String> = if secrets_allowed { vec![] } else { paths(&new).into_iter().filter(|p| secret(p)).collect() };
    if !left_out.is_empty() {
        aside(&["update-index", "--force-remove", "-z", "--stdin"], Some(left_out.join("\0").as_bytes()))?;
    }
    let text = |b: Vec<u8>| Ok::<_, anyhow::Error>(String::from_utf8(b)?.trim().to_string());
    let tree = text(aside(&["write-tree"], None)?)?;
    let before = base.map(|b| git(root, &["rev-parse", &format!("{b}^{{tree}}")])).transpose()?;
    let commit = match base {
        Some(b) if before.as_ref() == Some(&tree) => b.to_string(),
        b => {
            let mut args = US.to_vec();
            args.extend(["commit-tree", &tree, "-m", "Unfinished work, saved by UltraSync"]);
            args.extend(b.iter().flat_map(|b| ["-p", b]));
            text(aside(&args, None)?)?
        }
    };
    let carrier = tmp.join("carrier");
    let format = git(root, &["rev-parse", "--show-object-format"])?;
    git(tmp, &["init", "--quiet", "--bare", &format!("--object-format={format}"), "carrier"])?;
    fs::write(carrier.join("objects/info/alternates"), format!("{}\n{}\n", slashes(&objects), slashes(&theirs)))?;
    Ok(Aside { commit, tree, left_out, carrier })
}

/// Files in these commits that look like passwords.
fn secrets_in(root: &Path, commits: &[String]) -> Result<Vec<String>> {
    let mut found = std::collections::BTreeSet::new();
    for c in commits {
        found.extend(paths(&run(root, &[], &["ls-tree", "-r", "-z", "--name-only", c], None)?).into_iter().filter(|p| secret(p)));
    }
    Ok(found.into_iter().collect())
}

/// A copy of a project with its whole history.
#[derive(Clone, Debug, PartialEq)]
pub struct Copy {
    /// Different whenever anything in it is.
    pub key: String,
    /// New files that look like passwords and are not in it.
    pub left_out: Vec<String>,
}

/// Writes all branches, tags, stashes and unfinished work into one file, which
/// `git clone` can open. What is not on a branch gets one named `usync-backup/...`.
/// Changes nothing in the project. Without a change since `last`, no file is written.
pub fn backup(dir: &Path, bundle: &Path, secrets_allowed: bool, last: Option<&str>) -> Result<Copy> {
    let ask = |what: &str| git(dir, &["rev-parse", "--path-format=absolute", what]);
    let root = root(dir)?;
    let (own, common) = (PathBuf::from(ask("--absolute-git-dir")?), PathBuf::from(ask("--git-common-dir")?));
    ensure!(git(dir, &["rev-parse", "--is-shallow-repository"])? == "false", "GIT_SHALLOW: only a part of the history is here, run git fetch --unshallow first");
    let base = git(&root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).ok();

    let mut refs: Vec<(String, String)> = vec![];
    for line in git(&root, &["for-each-ref", "--format=%(objectname) %(refname)", "refs/heads", "refs/tags"])?.lines() {
        let (id, name) = line.split_once(' ').context("unexpected answer of git")?;
        refs.push((name.into(), id.into()));
    }
    let mut hidden = vec![];
    for (i, line) in git(&root, &["stash", "list", "--format=%H %P"])?.lines().enumerate() {
        // A stash keeps new files and what was staged in commits of their own.
        let parts: Vec<String> = line.split_whitespace().map(String::from).collect();
        let id = parts.first().context("unexpected answer of git")?.clone();
        if !secrets_allowed && !secrets_in(&root, &parts)?.is_empty() {
            hidden.push(format!("stash@{{{i}}}"));
        } else {
            refs.push((format!("refs/heads/usync-backup/stash-{i}"), id));
        }
    }
    let head = git(&root, &["symbolic-ref", "--quiet", "HEAD"]).ok();
    if let (Some(base), None) = (&base, &head) {
        refs.push(("refs/heads/usync-backup/detached".into(), base.clone()));
    }
    if !secrets_allowed {
        let mut commits: Vec<String> = refs.iter().map(|(_, id)| format!("{id}^{{tree}}")).collect();
        commits.sort();
        commits.dedup();
        let found = secrets_in(&root, &commits)?;
        ensure!(found.is_empty(), "SECRET_IN_GIT: {}", found.join(", "));
    }

    let tmp = tempfile::tempdir()?;
    let aside = set_aside(&root, &own, &common, base.as_deref(), tmp.path(), secrets_allowed)?;
    let mut key = blake3::Hasher::new();
    // Not the commit, which has the time in it.
    for (name, id) in refs.iter().map(|(a, b)| (a.as_str(), b.as_str())).chain([(head.as_deref().unwrap_or_default(), aside.tree.as_str())]) {
        key.update(format!("{name} {id}\n").as_bytes());
    }
    let copy = Copy { key: key.finalize().to_hex().to_string(), left_out: [aside.left_out, hidden].concat() };
    if last == Some(copy.key.as_str()) {
        return Ok(copy);
    }
    if Some(&aside.commit) != base.as_ref() {
        refs.push(("refs/heads/usync-backup/unfinished".into(), aside.commit));
    }
    let list: String = refs.iter().map(|(name, id)| format!("create {name} {id}\n")).collect();
    run(&aside.carrier, &[], &["update-ref", "--stdin"], Some(list.as_bytes()))?;
    // Where a clone begins.
    let begin = match (&base, &head) {
        (Some(_), Some(h)) => h.as_str(),
        (Some(_), None) => "refs/heads/usync-backup/detached",
        (None, _) => "refs/heads/usync-backup/unfinished",
    };
    git(&aside.carrier, &["symbolic-ref", "HEAD", begin])?;
    let file = slashes(&std::path::absolute(bundle)?);
    git(&aside.carrier, &["bundle", "create", "--quiet", &file, "HEAD", "--branches", "--tags"])?;
    git(&aside.carrier, &["bundle", "verify", "--quiet", &file])?;
    Ok(copy)
}

/// Whether a file from [`backup`] is of this project: they have a commit in common.
pub fn is_copy_of(dir: &Path, bundle: &Path) -> bool {
    let Ok(heads) = std::path::absolute(bundle).map_err(Into::into).and_then(|b| git(dir, &["bundle", "list-heads", &slashes(&b)])) else { return false };
    heads.lines().filter_map(|l| l.split_whitespace().next()).any(|id| git(dir, &["cat-file", "-e", id]).is_ok())
}

/// Packs the project that contains `dir`. Changes nothing in it.
pub fn pack(dir: &Path, bundle: &Path, secrets_allowed: bool) -> Result<Snapshot> {
    let ask = |what: &str| git(dir, &["rev-parse", "--path-format=absolute", what]);
    let root = root(dir)?;
    let (own, common) = (PathBuf::from(ask("--absolute-git-dir")?), PathBuf::from(ask("--git-common-dir")?));
    let inside = git(dir, &["rev-parse", "--show-prefix"])?.trim_end_matches('/').to_string();
    ensure!(git(dir, &["rev-parse", "--is-shallow-repository"])? == "false", "GIT_SHALLOW: only a part of the history is here, run git fetch --unshallow first");
    for unfinished in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"] {
        ensure!(!own.join(unfinished).exists(), "GIT_BUSY: finish or abort the merge or rebase in this project first");
    }
    let base = git(&root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).ok();
    if let (Some(base), false) = (&base, secrets_allowed) {
        let found = secrets_in(&root, std::slice::from_ref(base))?;
        ensure!(found.is_empty(), "SECRET_IN_GIT: {}", found.join(", "));
    }

    let tmp = tempfile::tempdir()?;
    let Aside { commit, left_out, carrier, .. } = set_aside(&root, &own, &common, base.as_deref(), tmp.path(), secrets_allowed)?;
    // A bundle needs a branch, and that must not appear in the project.
    git(&carrier, &["update-ref", OUT, &commit])?;
    git(&carrier, &["bundle", "create", "--quiet", &slashes(&std::path::absolute(bundle)?), OUT])?;

    let config = |key: &str| git(&root, &["config", "--get", key]).unwrap_or_default();
    Ok(Snapshot { author: (config("user.name"), config("user.email")), root, inside, base, commit, left_out })
}

/// Puts a packed project into `to` and starts `branch` there. Ignored files
/// from the last time, such as installed packages, stay.
pub fn unpack(bundle: &Path, to: &Path, branch: &str, author: &(String, String)) -> Result<()> {
    let bundle = std::path::absolute(bundle)?.to_string_lossy().replace('\\', "/");
    let open = || -> Result<()> {
        fs::create_dir_all(to)?;
        git(to, &["init", "--quiet"])?;
        git(to, &["config", "core.longpaths", "true"])?;
        for (key, value) in [("user.name", &author.0), ("user.email", &author.1)] {
            git(to, &["config", key, if value.is_empty() { "UltraSync" } else { value }])?;
        }
        // The last work may have ended in the middle of anything.
        for lock in ["index.lock", "HEAD.lock"] {
            let _ = fs::remove_file(to.join(".git").join(lock));
        }
        for left in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
            let _ = fs::remove_file(to.join(".git").join(left));
        }
        for left in ["rebase-merge", "rebase-apply"] {
            let _ = fs::remove_dir_all(to.join(".git").join(left));
        }
        git(to, &["fetch", "--quiet", "--no-tags", &bundle, &format!("+{OUT}:refs/usync/start")])?;
        git(to, &["checkout", "--quiet", "--force", "--detach", "refs/usync/start"])?;
        for old in git(to, &["for-each-ref", "--format=%(refname)", "refs/heads"])?.lines() {
            git(to, &["update-ref", "-d", old])?;
        }
        git(to, &["checkout", "--quiet", "-b", branch])?;
        git(to, &["clean", "--quiet", "--force", "-d"])?;
        Ok(())
    };
    if open().is_err() {
        // A damaged copy is worth nothing, and all of it can be made again.
        fs::remove_dir_all(to).with_context(|| format!("removing {}", to.display()))?;
        open()?;
    }
    Ok(())
}

/// What the work on the other PC has led to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    /// New commits, without the one that carried unfinished work there.
    pub commits: usize,
    pub files: usize,
    /// Changes that nobody had committed, which are now one more commit.
    pub uncommitted: bool,
}

/// Packs everything that is new since [`unpack`]. Uncommitted changes become a
/// commit first. Without any change no bundle is written.
pub fn finish(repo: &Path, base: Option<&str>, bundle: &Path) -> Result<Outcome> {
    let start = "refs/usync/start";
    git(repo, &["add", "--all"])?;
    let new = paths(&run(repo, &[], &["diff-index", "--cached", "--name-only", "--diff-filter=A", "-z", "HEAD"], None)?);
    let secrets: Vec<_> = new.into_iter().filter(|p| secret(p)).collect();
    if !secrets.is_empty() {
        run(repo, &[], &["update-index", "--force-remove", "-z", "--stdin"], Some(secrets.join("\0").as_bytes()))?;
    }
    let uncommitted = !run(repo, &[], &["diff-index", "--cached", "--name-only", "HEAD"], None)?.is_empty();
    if uncommitted {
        git(repo, &["commit", "--quiet", "--no-verify", "-m", "Uncommitted changes, saved by UltraSync"])?;
    }
    // Everything counts, also what was done on another branch.
    if git(repo, &["symbolic-ref", "--quiet", "HEAD"]).is_err() {
        git(repo, &["branch", "--force", "detached", "HEAD"])?;
    }
    let commits: usize = git(repo, &["rev-list", "--count", "--branches", "--not", start])?.parse()?;
    let files = run(repo, &[], &["diff", "--name-only", "-z", start, "HEAD"], None)?;
    if commits > 0 {
        let to = std::path::absolute(bundle)?.to_string_lossy().replace('\\', "/");
        let mut args = vec!["bundle", "create", "--quiet", &to, "--branches"];
        args.extend(base.iter().flat_map(|b| ["--not", b]));
        git(repo, &args)?;
    }
    Ok(Outcome { commits, files: paths(&files).len(), uncommitted })
}

/// Adds the finished work to the project as new branches and returns their
/// names, the main one first. Nothing else in the project changes.
pub fn bring(root: &Path, bundle: &Path, branch: &str) -> Result<Vec<String>> {
    let bundle = std::path::absolute(bundle)?.to_string_lossy().replace('\\', "/");
    let heads = git(root, &["bundle", "list-heads", &bundle])?;
    let mut heads: Vec<&str> = heads.lines().filter_map(|l| l.split_once(' ')?.1.strip_prefix("refs/heads/")).collect();
    ensure!(!heads.is_empty(), "the other PC sent no branch");
    heads.sort_by_key(|h| *h != branch);
    let free = |wanted: String| {
        (1..)
            .map(|n| if n == 1 { wanted.clone() } else { format!("{wanted}-{n}") })
            .find(|b| git(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{b}")]).is_err())
            .expect("endless")
    };
    let mut names = vec![];
    for h in heads {
        let name = free(if h == branch { h.to_string() } else { format!("{branch}-{}", h.replace('/', "-")) });
        git(root, &["fetch", "--quiet", "--no-tags", "--no-prune", "--no-write-fetch-head", &bundle, &format!("refs/heads/{h}:refs/heads/{name}")])?;
        names.push(name);
    }
    Ok(names)
}

/// Takes the work of a branch over into what is open in the project: as its
/// commits if nothing is unfinished here, otherwise as changes in the files.
/// All or nothing; without success the project stays as it was.
pub fn adopt(root: &Path, branch: &str, start: &str) -> Result<()> {
    let range = format!("{start}..refs/heads/{branch}");
    let main = format!("refs/heads/{branch}");
    if git(root, &["status", "--porcelain"])?.is_empty() {
        let same = git(root, &["rev-parse", "HEAD"])? == start;
        if same && git(root, &["merge", "--quiet", "--ff-only", &main]).is_ok() {
            return Ok(());
        }
        if git(root, &["cherry-pick", "--allow-empty", &range]).is_ok() {
            return Ok(());
        }
        let _ = git(root, &["cherry-pick", "--abort"]);
    }
    let changes = run(root, &[], &["diff", "--binary", "--full-index", start, &main], None)?;
    if changes.is_empty() {
        return Ok(());
    }
    // Checks every file before it writes the first one.
    run(root, &[], &["apply", "--whitespace=nowarn", "-"], Some(&changes)).context("CHANGED_HERE: the same places were changed here in the meantime")?;
    Ok(())
}

/// Removes branches that came back.
pub fn discard(root: &Path, branches: &[String]) -> Result<()> {
    for b in branches.iter().filter(|b| b.starts_with("usync/")) {
        // One that the user is on, or has removed, is not our business.
        let _ = git(root, &["branch", "--quiet", "-D", b]);
    }
    Ok(())
}

/// The changes of a branch as text, with a summary first.
pub fn changes(root: &Path, branch: &str, start: &str) -> Result<String> {
    let args = ["-c", "core.quotepath=false", "diff", "--no-color", "--stat=100", "--patch", start, &format!("refs/heads/{branch}")];
    Ok(String::from_utf8_lossy(&run(root, &[], &args, None)?).trim_end().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, text: &str) {
        let p = dir.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn read(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(name)).unwrap().replace("\r\n", "\n")
    }

    fn commit(dir: &Path, text: &str) {
        git(dir, &["add", "--all"]).unwrap();
        git(dir, &["commit", "--quiet", "-m", text]).unwrap();
    }

    fn project(dir: &Path) -> PathBuf {
        let p = dir.join("project");
        fs::create_dir(&p).unwrap();
        git(&p, &["init", "--quiet", "-b", "main"]).unwrap();
        git(&p, &["config", "user.name", "Someone"]).unwrap();
        git(&p, &["config", "user.email", "someone@example.invalid"]).unwrap();
        write(&p, ".gitignore", "ignored/\n.env.local\n");
        write(&p, "a.txt", "a1\n");
        write(&p, "b.txt", "b1\n");
        write(&p, "src/c.txt", "c1\n");
        commit(&p, "first");
        p
    }

    /// Everything git and the user can see: any difference is a failure.
    fn everything(p: &Path) -> Vec<(String, Vec<u8>)> {
        fn walk(d: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            for e in fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
                if e.is_dir() {
                    walk(&e, root, out);
                } else {
                    out.push((e.strip_prefix(root).unwrap().to_string_lossy().into_owned(), fs::read(&e).unwrap()));
                }
            }
        }
        let mut out = vec![];
        walk(p, p, &mut out);
        out.sort();
        out
    }

    #[test]
    fn a_backup_has_everything_but_passwords() {
        let d = tempfile::tempdir().unwrap();
        let p = project(d.path());
        git(&p, &["checkout", "--quiet", "-b", "idea"]).unwrap();
        write(&p, "idea.txt", "idea\n");
        commit(&p, "only here");
        git(&p, &["tag", "-a", "v1", "-m", "one"]).unwrap();
        git(&p, &["checkout", "--quiet", "main"]).unwrap();
        for (n, file) in [("one", "x.txt"), ("two", "sub/.env")] {
            write(&p, file, n);
            git(&p, &["stash", "push", "--quiet", "--include-untracked"]).unwrap();
        }
        write(&p, "a.txt", "unfinished\n");
        write(&p, "new.txt", "new\n");
        write(&p, ".env", "PASSWORD=1");
        let before = everything(&p);
        let bundle = d.path().join("project.bundle");
        let copy = backup(&p.join("src"), &bundle, false, None).unwrap();
        assert!(before == everything(&p), "the backup changed the project");
        assert_eq!(copy.left_out, [".env", "stash@{0}"]);

        // Only git is needed to get all of it back.
        git(d.path(), &["clone", "--quiet", "project.bundle", "back"]).unwrap();
        let back = d.path().join("back");
        assert_eq!((git(&back, &["branch", "--show-current"]).unwrap().as_str(), read(&back, "a.txt").as_str()), ("main", "a1\n"));
        let shows = |what: &str| git(&back, &["show", what]);
        assert_eq!(shows("origin/idea:idea.txt").unwrap(), "idea");
        assert_eq!(shows("v1:idea.txt").unwrap(), "idea");
        assert_eq!(shows("origin/usync-backup/unfinished:a.txt").unwrap(), "unfinished");
        assert_eq!(shows("origin/usync-backup/unfinished:new.txt").unwrap(), "new");
        assert_eq!(shows("origin/usync-backup/stash-1^3:x.txt").unwrap(), "one");
        assert!(shows("origin/usync-backup/unfinished:.env").is_err() && shows("origin/usync-backup/stash-0").is_err());

        // Another project may have the same name, and must not replace this one.
        assert!(is_copy_of(&p, &bundle));
        let other = d.path().join("other");
        fs::create_dir(&other).unwrap();
        let other = project(&other);
        write(&other, "a.txt", "something else\n");
        commit(&other, "second");
        assert!(!is_copy_of(&other, &d.path().join("nothing.bundle")));
        backup(&other, &d.path().join("other.bundle"), false, None).unwrap();
        assert!(!is_copy_of(&p, &d.path().join("other.bundle")));

        // Without a change there is nothing to write, and any change counts.
        fs::remove_file(&bundle).unwrap();
        let again = |last: &Copy| backup(&p, &bundle, false, Some(&last.key)).unwrap();
        assert!(again(&copy) == copy && !bundle.exists());
        git(&p, &["branch", "another"]).unwrap();
        let next = again(&copy);
        assert!(next != copy && bundle.exists());

        git(&p, &["checkout", "--quiet", "--detach", "idea"]).unwrap();
        assert!(again(&next) != next);
        git(d.path(), &["clone", "--quiet", "project.bundle", "detached"]).unwrap();
        assert_eq!(read(&d.path().join("detached"), "idea.txt"), "idea\n");

        write(&p, "server.key", "x");
        commit(&p, "a mistake");
        let e = backup(&p, &bundle, false, None).unwrap_err().to_string();
        assert!(e.contains("SECRET_IN_GIT: .env, server.key"), "{e}");
        backup(&p, &bundle, true, None).unwrap();

        // One without any commit yet.
        let fresh = d.path().join("fresh");
        fs::create_dir(&fresh).unwrap();
        git(&fresh, &["init", "--quiet"]).unwrap();
        write(&fresh, "a.txt", "first\n");
        backup(&fresh, &bundle, false, None).unwrap();
        git(d.path(), &["clone", "--quiet", "project.bundle", "first"]).unwrap();
        assert_eq!(read(&d.path().join("first"), "a.txt"), "first\n");
    }

    #[test]
    fn unfinished_work_travels_and_the_project_is_not_touched() {
        let d = tempfile::tempdir().unwrap();
        let p = project(d.path());
        write(&p, "a.txt", "a2\n");
        write(&p, "staged.txt", "s\n");
        git(&p, &["add", "staged.txt"]).unwrap();
        write(&p, "staged.txt", "s2\n");
        fs::remove_file(p.join("b.txt")).unwrap();
        write(&p, "new dir/ž.txt", "new\n");
        write(&p, "ignored/big", "x");
        write(&p, ".env.local", "PASSWORD=1");
        write(&p, "sub/.env", "PASSWORD=2");
        let before = everything(&p);
        let bundle = d.path().join("out.bundle");
        let s = pack(&p.join("src"), &bundle, false).unwrap();
        assert!(before == everything(&p), "packing changed the project");
        assert!(s.unfinished());
        assert_eq!((s.inside.as_str(), s.left_out.as_slice()), ("src", &["sub/.env".to_string()][..]));

        let there = d.path().join("there");
        unpack(&bundle, &there, "usync/night", &s.author).unwrap();
        assert_eq!((read(&there, "a.txt"), read(&there, "staged.txt"), read(&there, "new dir/ž.txt")), ("a2\n".into(), "s2\n".into(), "new\n".into()));
        for gone in ["b.txt", "ignored", ".env.local", "sub/.env"] {
            assert!(!there.join(gone).exists(), "{gone}");
        }
        assert_eq!(git(&there, &["status", "--porcelain"]).unwrap(), "");
        assert_eq!(git(&there, &["log", "--format=%s"]).unwrap(), "Unfinished work, saved by UltraSync\nfirst");
    }

    #[test]
    fn the_result_is_a_branch_and_edits_made_meanwhile_stay() {
        let d = tempfile::tempdir().unwrap();
        let p = project(d.path());
        write(&p, "a.txt", "a2\n");
        let (out, back) = (d.path().join("out.bundle"), d.path().join("back.bundle"));
        let s = pack(&p, &out, false).unwrap();
        let there = d.path().join("there");
        unpack(&out, &there, "usync/night", &s.author).unwrap();
        // The night: one commit, one more branch, and something not committed.
        write(&there, "a.txt", "a3\n");
        commit(&there, "night");
        git(&there, &["checkout", "--quiet", "-b", "idea/one"]).unwrap();
        write(&there, "idea.txt", "i\n");
        commit(&there, "idea");
        git(&there, &["checkout", "--quiet", "usync/night"]).unwrap();
        write(&there, "late.txt", "l\n");
        write(&there, "key.pem", "secret");
        let o = finish(&there, s.base.as_deref(), &back).unwrap();
        assert_eq!(o, Outcome { commits: 3, files: 2, uncommitted: true });

        // Meanwhile here: the same file, a commit and something staged.
        write(&p, "b.txt", "b2\n");
        git(&p, &["add", "b.txt"]).unwrap();
        git(&p, &["commit", "--quiet", "-m", "day"]).unwrap();
        write(&p, "a.txt", "edited in the morning\n");
        write(&p, "src/c.txt", "c2\n");
        git(&p, &["add", "src/c.txt"]).unwrap();
        let state = |p: &Path| (git(p, &["status", "--porcelain=v2", "--branch"]).unwrap(), git(p, &["diff"]).unwrap(), git(p, &["diff", "--cached"]).unwrap());
        let before = state(&p);
        let names = bring(&p, &back, "usync/night").unwrap();
        assert_eq!(names, ["usync/night", "usync/night-idea-one"]);
        assert_eq!(before, state(&p));
        assert_eq!(read(&p, "a.txt"), "edited in the morning\n");
        assert_eq!(git(&p, &["show", "usync/night:a.txt"]).unwrap(), "a3");
        assert_eq!(git(&p, &["show", "usync/night:late.txt"]).unwrap(), "l");
        assert!(git(&p, &["show", "usync/night:key.pem"]).is_err());
        assert_eq!(git(&p, &["log", "-1", "--format=%an", "usync/night~1"]).unwrap(), "Someone");
        // The same again must not replace the first one.
        assert_eq!(bring(&p, &back, "usync/night").unwrap()[0], "usync/night-2");
    }

    #[test]
    fn a_clean_project_gets_no_extra_commit_and_no_result_without_changes() {
        let d = tempfile::tempdir().unwrap();
        let p = project(d.path());
        let (out, back) = (d.path().join("out.bundle"), d.path().join("back.bundle"));
        let s = pack(&p, &out, false).unwrap();
        assert!(!s.unfinished());
        let there = d.path().join("there");
        unpack(&out, &there, "usync/x", &s.author).unwrap();
        assert_eq!(finish(&there, s.base.as_deref(), &back).unwrap(), Outcome::default());
        assert!(!back.exists());

        // The next evening: installed packages are still there, leftovers are not.
        write(&there, "ignored/package", "installed");
        write(&there, "leftover.txt", "x");
        write(&there, "a.txt", "broken");
        write(&there, ".git/index.lock", "");
        write(&p, "a.txt", "a5\n");
        let s = pack(&p, &out, false).unwrap();
        unpack(&out, &there, "usync/y", &s.author).unwrap();
        assert_eq!((read(&there, "a.txt"), read(&there, "ignored/package")), ("a5\n".into(), "installed".into()));
        assert!(!there.join("leftover.txt").exists());
        assert_eq!(git(&there, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).unwrap(), "usync/y");
        // Even a destroyed copy is no problem.
        fs::remove_dir_all(there.join(".git/objects")).unwrap();
        unpack(&out, &there, "usync/z", &s.author).unwrap();
        assert_eq!(read(&there, "a.txt"), "a5\n");
    }

    #[test]
    fn a_result_is_taken_over_whole_or_not_at_all() {
        let d = tempfile::tempdir().unwrap();
        let (out, back) = (d.path().join("out.bundle"), d.path().join("back.bundle"));
        let there = d.path().join("there");
        let p = project(d.path());
        // Windows line ends here, as with the usual settings of git.
        git(&p, &["config", "core.autocrlf", "true"]).unwrap();
        write(&p, "long.txt", &(1..40).map(|n| format!("line {n}\r\n")).collect::<String>());
        commit(&p, "long");
        let night = |name: &str, finished: bool| {
            let s = pack(&p, &out, false).unwrap();
            assert_eq!(s.unfinished(), !finished);
            unpack(&out, &there, name, &s.author).unwrap();
            write(&there, "long.txt", &read(&there, "long.txt").replace("line 5\n", "line five\n"));
            write(&there, "new.txt", "n\n");
            commit(&there, "night");
            finish(&there, s.base.as_deref(), &back).unwrap();
            bring(&p, &back, name).unwrap();
            s
        };
        // Nothing unfinished: the commit itself arrives.
        let s = night("usync/1", true);
        adopt(&p, "usync/1", &s.commit).unwrap();
        assert_eq!(git(&p, &["log", "-1", "--format=%s"]).unwrap(), "night");
        git(&p, &["reset", "--quiet", "--hard", "HEAD~1"]).unwrap();
        // A commit of the day in between: it is added after it.
        write(&p, "a.txt", "day\n");
        commit(&p, "day");
        adopt(&p, "usync/1", &s.commit).unwrap();
        assert_eq!(git(&p, &["log", "-2", "--format=%s"]).unwrap(), "night\nday");
        git(&p, &["reset", "--quiet", "--hard", "HEAD~1"]).unwrap();

        // Something unfinished here: only files change, and the edits stay.
        write(&p, "b.txt", "unfinished\n");
        let s = night("usync/2", false);
        let long = fs::read_to_string(p.join("long.txt")).unwrap();
        write(&p, "long.txt", &long.replace("line 30\r\n", "line thirty\r\n"));
        adopt(&p, "usync/2", &s.commit).unwrap();
        let long = read(&p, "long.txt");
        assert!(long.contains("line five\n") && long.contains("line thirty\n"));
        assert_eq!((read(&p, "b.txt"), read(&p, "new.txt")), ("unfinished\n".into(), "n\n".into()));
        assert_eq!(git(&p, &["log", "-1", "--format=%s"]).unwrap(), "day");
        assert!(changes(&p, "usync/2", &s.commit).unwrap().contains("+line five"));

        // The same place changed in both: nothing at all happens.
        fs::remove_file(p.join("new.txt")).unwrap();
        write(&p, "long.txt", &(1..40).map(|n| format!("mine {n}\r\n")).collect::<String>());
        let before = git(&p, &["status", "--porcelain=v2"]).unwrap();
        assert!(adopt(&p, "usync/2", &s.commit).unwrap_err().to_string().contains("CHANGED_HERE"));
        assert_eq!(git(&p, &["status", "--porcelain=v2"]).unwrap(), before);
        assert!(!p.join("new.txt").exists());
        discard(&p, &["usync/2".into(), "main".into()]).unwrap();
        assert_eq!(git(&p, &["branch", "--format=%(refname:short)"]).unwrap(), "main\nusync/1");
    }

    #[test]
    fn what_cannot_travel_is_refused_with_a_reason() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("out.bundle");
        let why = |dir: &Path| pack(dir, &out, false).unwrap_err().chain().map(|e| e.to_string()).collect::<String>();
        fs::create_dir(d.path().join("plain")).unwrap();
        assert!(why(&d.path().join("plain")).contains("NOT_GIT"));

        let p = project(d.path());
        git(&p, &["checkout", "--quiet", "-b", "other"]).unwrap();
        write(&p, "a.txt", "other\n");
        commit(&p, "other");
        git(&p, &["checkout", "--quiet", "main"]).unwrap();
        write(&p, "a.txt", "main\n");
        commit(&p, "main");
        assert!(git(&p, &["merge", "other"]).is_err());
        assert!(why(&p).contains("GIT_BUSY"));
        git(&p, &["merge", "--abort"]).unwrap();

        write(&p, "config/.env", "PASSWORD=3");
        write(&p, ".env.example", "PASSWORD=");
        commit(&p, "oops");
        assert!(why(&p).ends_with("SECRET_IN_GIT: config/.env"));
        assert!(pack(&p, &out, true).unwrap().left_out.is_empty());
    }

    #[test]
    fn a_project_without_commits_and_a_second_worktree_work_too() {
        let d = tempfile::tempdir().unwrap();
        let (out, back) = (d.path().join("out.bundle"), d.path().join("back.bundle"));
        let empty = d.path().join("empty");
        fs::create_dir(&empty).unwrap();
        git(&empty, &["init", "--quiet", "-b", "main"]).unwrap();
        write(&empty, "a.txt", "a\n");
        let s = pack(&empty, &out, false).unwrap();
        assert!(s.base.is_none() && s.unfinished());
        let there = d.path().join("there");
        unpack(&out, &there, "usync/n", &s.author).unwrap();
        write(&there, "b.txt", "b\n");
        finish(&there, None, &back).unwrap();
        assert_eq!(bring(&empty, &back, "usync/n").unwrap(), ["usync/n"]);

        let p = project(d.path());
        let tree = d.path().join("tree");
        git(&p, &["worktree", "add", "--quiet", "-b", "side", &tree.to_string_lossy()]).unwrap();
        write(&tree, "a.txt", "side\n");
        let s = pack(&tree, &out, false).unwrap();
        unpack(&out, &there, "usync/n", &s.author).unwrap();
        assert_eq!(read(&there, "a.txt"), "side\n");
    }
}

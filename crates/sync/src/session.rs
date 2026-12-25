//! One synchronization of one folder. The side that starts it decides
//! everything; the other one lists its files and does as asked, but checks each
//! request against its own folder and never loses a file, see [`crate::disk`].
use crate::{
    decide::{self, decide, Act},
    disk,
    index::{self, is_blocked, key, scan, Item, Scan},
    transfer::{blocking, busy, read, receive, resolve, send, write, Phase, Results, Side, SMALL},
};
use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};
use usync_core::protocol::Mode;
use usync_net::Stream;

/// Bytes of paths in one message, well below the frame limit.
const LIST_CHUNK: usize = 24 * 1024;
const BATCH_FILES: usize = 200;
const BATCH_BYTES: u64 = 64 << 20;

#[derive(Debug, Serialize, Deserialize)]
pub enum Msg {
    Running,
    Fail(String),
    // The list of the side that answers.
    Items(Vec<Listed>),
    Blocked(Vec<String>),
    End { skip: Vec<String>, vanishing: bool },
    /// The starter has these files. Answer: `Need`, then after the files `Done`.
    Offer(Vec<Item>),
    Need(Vec<u32>),
    /// The starter wants these files. Answer: a `File` with content for each.
    Want(Vec<Item>),
    /// Followed by the content. Large files: hashes of all blocks, then the
    /// receiver answers `Missing` and a bitmap, then come the missing blocks.
    File { ok: bool },
    Missing,
    /// Answer to all of the following: `Done`.
    Delete(Vec<String>),
    /// Rename your version, both sides changed this file. Answer: `Renamed`,
    /// or `Done` with the error.
    Aside(String),
    /// New name of the older version. Without `Aside`, the starter's was older.
    Renamed(String),
    Agree(Vec<String>),
    Done(Vec<Option<String>>),
    /// The end. `deletes` wait for the user's consent.
    Bye { deletes: u64, problems: u64 },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Listed {
    pub path: String,
    /// `None` for a file that was deleted.
    pub item: Option<(u64, u64, String)>,
    pub changed: bool,
}

/// What to do when many files disappeared at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Deletes {
    #[default]
    Ask,
    Allow,
    /// Bring the files back from the other side.
    Undo,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub pushed: u64,
    pub pulled: u64,
    pub deleted: u64,
    pub conflicts: Vec<String>,
    pub problems: Vec<(String, String)>,
    /// So many deletions wait for the user's consent.
    pub ask: u64,
    /// Deletions were put off, because files are still disappearing.
    pub held: bool,
    /// Something is left to do soon.
    pub again: bool,
}

fn chunks<T>(list: Vec<T>, len: impl Fn(&T) -> usize) -> Vec<Vec<T>> {
    let mut out = vec![vec![]];
    let mut size = 0;
    for x in list {
        let n = len(&x) + 160;
        if size + n > LIST_CHUNK && size > 0 {
            out.push(vec![]);
            size = 0;
        }
        size += n;
        out.last_mut().expect("never empty").push(x);
    }
    out.retain(|c| !c.is_empty());
    out
}

/// Groups files so that a lost connection costs little. Large ones go alone.
fn batches(items: Vec<Item>) -> Vec<Vec<Item>> {
    let (large, small): (Vec<_>, Vec<_>) = items.into_iter().partition(|i| i.size > SMALL);
    let mut out: Vec<Vec<Item>> = vec![];
    for c in chunks(small, |i| i.path.len()) {
        let mut now = vec![];
        let mut bytes = 0;
        for i in c {
            if now.len() == BATCH_FILES || bytes + i.size > BATCH_BYTES {
                out.push(std::mem::take(&mut now));
                bytes = 0;
            }
            bytes += i.size;
            now.push(i);
        }
        out.push(now);
    }
    out.extend(large.into_iter().map(|i| vec![i]));
    out
}

fn places(side: &Side) -> Arc<HashMap<String, String>> {
    let s = side.state.lock().unwrap();
    let items = s.files.values().filter_map(|k| k.item.as_ref());
    Arc::new(items.filter(|i| !i.is_dir()).map(|i| (i.hash.clone(), i.path.clone())).collect())
}

pub async fn look(side: &Side) -> Result<Scan> {
    let side = side.clone();
    blocking(move || look_now(&side)).await
}

fn look_now(side: &Side) -> Result<Scan> {
    side.show(|p| *p = crate::transfer::Progress { phase: Phase::Scanning, ..Default::default() });
    let mut state = side.state.lock().unwrap();
    scan(&side.root, &side.skip, &mut state, &|done, all| {
        side.show(|p| (p.files, p.files_total) = (done as u64, all as u64));
    })
}

/// Answers a session. `save` stores the state.
pub async fn answer(s: &mut Stream, mut side: Side, save: impl Fn() -> Result<()>) -> Result<Outcome> {
    let me = side.clone();
    let scan = busy(s, move || look_now(&me)).await?;
    side.places = places(&side);
    side.show(|p| p.phase = Phase::Comparing);
    let list: Vec<Listed> = {
        let state = side.state.lock().unwrap();
        let of = |(k, x): (&String, &index::Known)| Listed {
            path: x.item.as_ref().map_or_else(|| k.clone(), |i| i.path.clone()),
            item: x.item.as_ref().map(|i| (i.size, i.mtime, i.hash.clone())),
            changed: x.changed(),
        };
        state.files.iter().map(of).collect()
    };
    for c in chunks(list, |l| l.path.len()) {
        write(s, &Msg::Items(c)).await?;
    }
    for c in chunks(scan.blocked.clone(), String::len) {
        write(s, &Msg::Blocked(c)).await?;
    }
    write(s, &Msg::End { skip: side.skip.clone(), vanishing: scan.vanishing }).await?;

    let mut out = Outcome { problems: scan.problems, again: scan.unsettled, ..Default::default() };
    loop {
        match read(s).await? {
            Msg::Offer(items) => {
                side.show(|p| {
                    p.phase = Phase::Transferring;
                    p.files_total += items.len() as u64;
                    p.bytes_total += items.iter().map(|i| i.size).sum::<u64>();
                });
                let (me, list) = (side.clone(), items.clone());
                let (mut results, need) = busy(s, move || Ok(resolve(&me, &list))).await?;
                write(s, &Msg::Need(need.clone())).await?;
                receive(s, &side, &items, &need, &mut results).await?;
                out.pulled += results.iter().filter(|r| r.is_none()).count() as u64;
                write(s, &Msg::Done(short(results))).await?;
                save()?;
            }
            Msg::Want(items) => {
                side.show(|p| {
                    p.phase = Phase::Transferring;
                    p.files_total += items.len() as u64;
                    p.bytes_total += items.iter().map(|i| i.size).sum::<u64>();
                });
                let all: Vec<u32> = (0..items.len() as u32).collect();
                send(s, &side, &items, &all).await?;
                out.pushed += items.len() as u64;
            }
            Msg::Delete(paths) => {
                let me = side.clone();
                let results = busy(s, move || Ok(delete_all(&me, &paths))).await?;
                out.deleted += results.iter().filter(|r| r.is_none()).count() as u64;
                write(s, &Msg::Done(short(results))).await?;
            }
            Msg::Aside(path) => {
                let answer = match aside(&side, &path) {
                    Ok(name) => {
                        out.conflicts.push(name.clone());
                        Msg::Renamed(name)
                    }
                    Err(e) => Msg::Done(short(vec![Some(format!("{e:#}"))])),
                };
                write(s, &answer).await?;
            }
            Msg::Renamed(name) => out.conflicts.push(name),
            Msg::Agree(paths) => agree(&side, &paths),
            Msg::Bye { deletes, problems } => {
                out.ask = deletes;
                out.again |= problems > 0;
                save()?;
                write(s, &Msg::Done(vec![])).await?;
                return Ok(out);
            }
            _ => bail!("unexpected message"),
        }
    }
}

/// Keeps a list of errors below the frame limit.
fn short(mut r: Results) -> Results {
    for e in r.iter_mut().flatten() {
        *e = e.chars().take(100).collect();
    }
    r
}

fn agree(side: &Side, paths: &[String]) {
    let mut state = side.state.lock().unwrap();
    for p in paths {
        let k = key(p);
        if let Some(x) = state.files.get_mut(&k) {
            x.agreed = x.hash().map(String::from);
            if x.agreed.is_none() {
                state.files.remove(&k);
            }
        }
    }
}

fn delete_all(side: &Side, paths: &[String]) -> Results {
    let one = |p: &String| -> Result<()> {
        let k = key(p);
        let item = side.state.lock().unwrap().files.get(&k).and_then(|x| x.item.clone());
        if let Some(i) = item {
            disk::delete(&side.root, &i, &side.skip)?;
        }
        side.state.lock().unwrap().files.remove(&k);
        Ok(())
    };
    paths.iter().map(|p| one(p).err().map(|e| format!("{e:#}"))).collect()
}

fn aside(side: &Side, path: &str) -> Result<String> {
    let k = key(path);
    let mut state = side.state.lock().unwrap();
    let Some(item) = state.files.get(&k).and_then(|x| x.item.clone()) else { bail!("no such file") };
    let name = disk::set_aside(&side.root, &item, &side.pc)?;
    // The new name is found by the next scan.
    state.files.remove(&k);
    Ok(name)
}

#[derive(Default)]
struct Plan {
    push: Vec<Item>,
    pull: Vec<Item>,
    delete_here: Vec<Item>,
    delete_there: Vec<Item>,
    agree: Vec<String>,
    /// Here, there.
    conflicts: Vec<(Item, Item)>,
    /// Files, without folders, both had after the last time.
    agreed: usize,
}

impl Plan {
    fn new(side: &Side, mode: Mode, there: &BTreeMap<String, Listed>, blocked: &HashSet<&str>, skip: &[String]) -> Self {
        let state = side.state.lock().unwrap();
        let mut plan = Plan::default();
        let keys: std::collections::BTreeSet<&String> = state.files.keys().chain(there.keys()).collect();
        for k in keys {
            if is_blocked(blocked, k) || index::skipped(skip, k) {
                continue;
            }
            let (a, b) = (state.files.get(k), there.get(k));
            let other = b.and_then(|l| l.item.as_ref().map(|(size, mtime, hash)| Item {
                path: l.path.clone(),
                size: *size,
                mtime: *mtime,
                hash: hash.clone(),
            }));
            let here = decide::Side { hash: a.and_then(|x| x.hash()), changed: a.is_some_and(|x| x.changed()) };
            let theirs = decide::Side { hash: other.as_ref().map(|i| i.hash.as_str()), changed: b.is_some_and(|l| l.changed) };
            plan.agreed += a.is_some_and(|x| x.agreed.as_deref().is_some_and(|h| h != index::DIR)) as usize;
            let act = decide(mode, here, theirs);
            let mine = a.and_then(|x| x.item.clone());
            match (act, mine, other) {
                (Act::Push, Some(i), _) => plan.push.push(i),
                (Act::Pull, _, Some(i)) => plan.pull.push(i),
                (Act::DeleteHere, Some(i), _) => plan.delete_here.push(i),
                (Act::DeleteThere, _, Some(i)) => plan.delete_there.push(i),
                (Act::Conflict, Some(i), Some(j)) => plan.conflicts.push((i, j)),
                (Act::Agree | Act::Forget, ..) => plan.agree.push(k.clone()),
                _ => {}
            }
        }
        plan
    }

    /// A folder that became empty by accident must not empty the other one.
    fn check_deletes(&mut self, deletes: Deletes) -> u64 {
        let files = self.delete_here.iter().chain(&self.delete_there).filter(|i| !i.is_dir()).count();
        match deletes {
            Deletes::Undo => {
                self.push.append(&mut self.delete_here);
                self.pull.append(&mut self.delete_there);
                0
            }
            Deletes::Ask if files > 20 && files * 4 > self.agreed => {
                self.delete_here.clear();
                self.delete_there.clear();
                files as u64
            }
            _ => 0,
        }
    }
}

/// Files first, then folders from the innermost.
fn delete_order(mut items: Vec<Item>) -> Vec<String> {
    items.sort_by_key(|i| (i.is_dir(), std::cmp::Reverse(i.path.matches('/').count())));
    items.into_iter().map(|i| i.path).collect()
}

fn dirs_first(items: &mut [Item]) {
    items.sort_by(|a, b| b.is_dir().cmp(&a.is_dir()).then_with(|| a.path.cmp(&b.path)));
}

/// Runs a session on a connection opened with `OpenKind::Sync`. `scan` is the
/// result of [`look`] just before.
pub async fn drive(
    s: &mut Stream,
    mut side: Side,
    scan: Scan,
    mode: Mode,
    deletes: Deletes,
    save: impl Fn() -> Result<()>,
) -> Result<Outcome> {
    side.show(|p| *p = crate::transfer::Progress { phase: Phase::Comparing, ..Default::default() });
    side.places = places(&side);
    let mut there = BTreeMap::new();
    let mut blocked = scan.blocked;
    let mut skip = side.skip.clone();
    let mut vanishing = scan.vanishing;
    loop {
        match read(s).await? {
            Msg::Items(l) => there.extend(l.into_iter().map(|l| (key(&l.path), l))),
            Msg::Blocked(b) => blocked.extend(b),
            Msg::End { skip: more, vanishing: too } => {
                skip.extend(more);
                vanishing |= too;
                break;
            }
            _ => bail!("unexpected message"),
        }
    }
    let blocked: HashSet<&str> = blocked.iter().map(String::as_str).collect();
    let mut plan = Plan::new(&side, mode, &there, &blocked, &skip);
    let mut out = Outcome { problems: scan.problems, again: scan.unsettled, ..Default::default() };
    if vanishing {
        plan.delete_here.clear();
        plan.delete_there.clear();
        (out.held, out.again) = (true, true);
    }
    out.ask = plan.check_deletes(deletes);

    for (mine, theirs) in std::mem::take(&mut plan.conflicts) {
        // The newer version keeps the name. The other one gets a new name and
        // travels as a new file in the next session.
        let moved = if mine.mtime >= theirs.mtime {
            write(s, &Msg::Aside(theirs.path.clone())).await?;
            match read(s).await? {
                Msg::Renamed(name) => Ok(name),
                Msg::Done(e) => Err(anyhow::anyhow!(e.into_iter().flatten().next().unwrap_or_default())),
                _ => bail!("unexpected message"),
            }
        } else {
            let r = aside(&side, &mine.path);
            if let Ok(name) = &r {
                write(s, &Msg::Renamed(name.clone())).await?;
            }
            r
        };
        match moved {
            Ok(name) => {
                out.conflicts.push(name);
                out.again = true;
                if mine.mtime >= theirs.mtime { plan.push.push(mine) } else { plan.pull.push(theirs) }
            }
            Err(e) => out.problems.push((mine.path, format!("{e:#}"))),
        }
    }

    for c in chunks(plan.agree, String::len) {
        agree(&side, &c);
        write(s, &Msg::Agree(c)).await?;
    }
    dirs_first(&mut plan.push);
    dirs_first(&mut plan.pull);
    let all = || plan.push.iter().chain(&plan.pull);
    let (files, bytes) = (all().count() as u64, all().map(|i| i.size).sum());
    if files > 0 {
        side.show(|p| (p.phase, p.files_total, p.bytes_total) = (Phase::Transferring, files, bytes));
    }
    for batch in batches(plan.push) {
        write(s, &Msg::Offer(batch.clone())).await?;
        let Msg::Need(need) = read(s).await? else { bail!("unexpected message") };
        // What the other side already has is done.
        let left: HashSet<u32> = need.iter().copied().collect();
        let found = batch.iter().enumerate().filter(|(i, _)| !left.contains(&(*i as u32)));
        let (n, b) = found.fold((0, 0), |(n, b), (_, i)| (n + 1, b + i.size));
        side.show(|p| {
            p.files += n;
            p.bytes += b;
        });
        send(s, &side, &batch, &need).await?;
        let results = done(s, batch.len()).await?;
        let mut state = side.state.lock().unwrap();
        for (item, r) in batch.into_iter().zip(results) {
            match r {
                None => {
                    out.pushed += 1;
                    if let Some(k) = state.files.get_mut(&key(&item.path)) {
                        k.agreed = Some(item.hash);
                    }
                }
                Some(e) => out.problems.push((item.path, e)),
            }
        }
        drop(state);
        save()?;
    }
    for batch in batches(plan.pull) {
        let (me, list) = (side.clone(), batch.clone());
        let (mut results, need) = busy(s, move || Ok(resolve(&me, &list))).await?;
        side.show(|p| {
            p.files += (batch.len() - need.len()) as u64;
            let sent: u64 = need.iter().map(|&i| batch[i as usize].size).sum();
            p.bytes += batch.iter().map(|i| i.size).sum::<u64>() - sent;
        });
        if !need.is_empty() {
            let want: Vec<Item> = need.iter().map(|&i| batch[i as usize].clone()).collect();
            write(s, &Msg::Want(want)).await?;
            receive(s, &side, &batch, &need, &mut results).await?;
        }
        let mut agreed = vec![];
        for (item, r) in batch.into_iter().zip(results) {
            match r {
                None => {
                    out.pulled += 1;
                    agreed.push(item.path);
                }
                Some(e) => out.problems.push((item.path, e)),
            }
        }
        write(s, &Msg::Agree(agreed)).await?;
        save()?;
    }

    // Last, so that moved files could be copied from their old place.
    let paths = delete_order(plan.delete_here);
    let me = side.clone();
    let list = paths.clone();
    let results = busy(s, move || Ok(delete_all(&me, &list))).await?;
    let mut gone = vec![];
    for (p, r) in paths.into_iter().zip(results) {
        match r {
            None => gone.push(p),
            Some(e) if e == disk::NOT_EMPTY => out.again = true,
            Some(e) => out.problems.push((p, e)),
        }
    }
    out.deleted += gone.len() as u64;
    for c in chunks(gone, String::len) {
        write(s, &Msg::Agree(c)).await?;
    }
    for c in chunks(delete_order(plan.delete_there), String::len) {
        write(s, &Msg::Delete(c.clone())).await?;
        let results = done(s, c.len()).await?;
        for (p, r) in c.into_iter().zip(results) {
            match r {
                None => {
                    out.deleted += 1;
                    side.state.lock().unwrap().files.remove(&key(&p));
                }
                Some(e) if e == disk::NOT_EMPTY => out.again = true,
                Some(e) => out.problems.push((p, e)),
            }
        }
    }
    save()?;
    write(s, &Msg::Bye { deletes: out.ask, problems: out.problems.len() as u64 }).await?;
    done(s, 0).await?;
    Ok(out)
}

async fn done(s: &mut Stream, count: usize) -> Result<Results> {
    let Msg::Done(r) = read(s).await? else { bail!("unexpected message") };
    ensure!(r.len() == count, "unexpected answer");
    Ok(r)
}

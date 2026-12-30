//! `taskkill.exe` on a silent PC is this program. The one of Windows first asks a
//! service that commands there may not talk to, so it ends nothing, and whoever
//! starts a server for its tests waits for its end for ever. This one does it by
//! itself. Windows still decides what may be ended: only what belongs to commands.
use std::{
    collections::HashSet,
    ffi::OsString,
    io::Error,
    mem::size_of,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
        Threading::{GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE},
    },
};

/// Nothing was found, as Windows says it.
const MISSING: i32 = 128;

#[derive(Debug, Default, PartialEq)]
struct Wanted {
    ids: Vec<u32>,
    /// In small letters, with or without a `*` at the end.
    names: Vec<String>,
    /// Also everything they have started.
    tree: bool,
    force: bool,
}

fn parse(words: &[OsString]) -> Result<Wanted, String> {
    let mut w = Wanted::default();
    let mut words = words.iter().map(|w| w.to_string_lossy());
    while let Some(word) = words.next() {
        let mut value = || words.next().ok_or(format!("Value expected for '{word}'."));
        match word.replacen('-', "/", 1).to_lowercase().as_str() {
            "/t" => w.tree = true,
            "/f" => w.force = true,
            "/pid" => {
                let v = value()?;
                w.ids.push(v.parse().map_err(|_| format!("'{v}' is not the number of a process."))?);
            }
            "/im" => w.names.push(value()?.to_lowercase()),
            _ => return Err(format!("Invalid argument/option - '{word}'.")),
        }
    }
    if w.ids.is_empty() && w.names.is_empty() {
        return Err("Neither /PID nor /IM were specified.".into());
    }
    Ok(w)
}

#[derive(Clone, Debug)]
struct Process {
    id: u32,
    parent: u32,
    name: String,
    /// When it began, or 0 if we may not know.
    begin: u64,
}

fn begin_of(id: u32) -> u64 {
    // SAFETY: the handle is checked and closed, and all four times are ours.
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if p.is_null() {
            return 0;
        }
        let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        let [a, b, c, d] = &mut t;
        let ok = GetProcessTimes(p, a, b, c, d) != 0;
        CloseHandle(p);
        if ok { u64::from(t[0].dwHighDateTime) << 32 | u64::from(t[0].dwLowDateTime) } else { 0 }
    }
}

fn all() -> std::io::Result<Vec<Process>> {
    let mut list = vec![];
    // SAFETY: the structure tells its own size, and the handle is checked and closed.
    unsafe {
        let s = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if s == INVALID_HANDLE_VALUE {
            return Err(Error::last_os_error());
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(s, &mut e) != 0;
        while more {
            let end = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..end]);
            list.push(Process { id: e.th32ProcessID, parent: e.th32ParentProcessID, name, begin: begin_of(e.th32ProcessID) });
            more = Process32NextW(s, &mut e) != 0;
        }
        CloseHandle(s);
    }
    Ok(list)
}

/// The processes to end, children before their parents, without ourselves.
fn choose<'a>(all: &'a [Process], w: &Wanted, me: u32) -> Vec<&'a Process> {
    let named = |p: &Process| {
        let name = p.name.to_lowercase();
        w.names.iter().any(|n| n.strip_suffix('*').map_or(*n == name, |start| name.starts_with(start)))
    };
    let mut found: Vec<&Process> = all.iter().filter(|p| p.id != 0 && (w.ids.contains(&p.id) || named(p))).collect();
    let mut seen: HashSet<u32> = found.iter().map(|p| p.id).collect();
    let mut i = 0;
    while w.tree && i < found.len() {
        let parent = found[i];
        // Windows gives numbers again, so a child is only what began after its parent.
        found.extend(all.iter().filter(|c| c.parent == parent.id && c.begin >= parent.begin && c.begin > 0 && seen.insert(c.id)));
        i += 1;
    }
    found.retain(|p| p.id != me);
    found.reverse();
    found
}

fn end(id: u32) -> std::io::Result<()> {
    // SAFETY: the handle is checked and closed.
    unsafe {
        let p = OpenProcess(PROCESS_TERMINATE, 0, id);
        if p.is_null() {
            return Err(Error::last_os_error());
        }
        let ended = if TerminateProcess(p, 1) != 0 { Ok(()) } else { Err(Error::last_os_error()) };
        CloseHandle(p);
        ended
    }
}

/// Says and returns the same as the one of Windows.
pub fn run(words: &[OsString]) -> i32 {
    let w = match parse(words) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 1;
        }
    };
    let all = match all() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 1;
        }
    };
    let mut code = 0;
    for id in w.ids.iter().filter(|id| !all.iter().any(|p| p.id == **id)) {
        eprintln!("ERROR: The process \"{id}\" not found.");
        code = MISSING;
    }
    let found = choose(&all, &w, std::process::id());
    if found.is_empty() && code == 0 {
        eprintln!("ERROR: The process \"{}\" not found.", w.names.join(", "));
        code = MISSING;
    }
    for p in found {
        // Asking politely needs a window, and nothing has one there.
        let r = if w.force { end(p.id).map_err(|e| e.to_string()) } else { Err("This process can only be terminated forcefully (with /F option).".into()) };
        match r {
            Ok(()) => println!("SUCCESS: The process with PID {} (child process of PID {}) has been terminated.", p.id, p.parent),
            // It may have ended by itself, for example together with its parent.
            Err(_) if w.force && !self::all().is_ok_and(|now| now.iter().any(|n| n.id == p.id && n.begin == p.begin)) => {}
            Err(e) => {
                eprintln!("ERROR: The process with PID {} (child process of PID {}) could not be terminated.\nReason: {e}", p.id, p.parent);
                code = 1;
            }
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn words(line: &str) -> Vec<OsString> {
        line.split_whitespace().map(Into::into).collect()
    }

    #[test]
    fn it_is_asked_like_the_one_of_windows() {
        for line in ["/pid 12 /T /F", "/PID 12 /t /f", "-pid 12 -T -F", "/T /F /PID 12"] {
            assert_eq!(parse(&words(line)), Ok(Wanted { ids: vec![12], tree: true, force: true, names: vec![] }), "{line}");
        }
        assert_eq!(parse(&words("/F /IM Node.exe /im next*")).unwrap().names, ["node.exe", "next*"]);
        for bad in ["", "/T /F", "/PID", "/PID x", "/FI STATUS", "/S pc /PID 1"] {
            assert!(parse(&words(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_what_was_started_by_it_belongs_to_a_tree() {
        let p = |id, parent, name: &str, begin| Process { id, parent, name: name.into(), begin };
        // 9 is older than 5, whose number belonged to its parent before. 8 is ours.
        let all = [p(1, 0, "cmd.exe", 1), p(5, 1, "Node.exe", 50), p(6, 5, "node.exe", 60), p(7, 6, "x.exe", 70), p(9, 5, "old.exe", 10), p(8, 5, "taskkill.exe", 80)];
        let ids = |line: &str| choose(&all, &parse(&words(line)).unwrap(), 8).iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids("/PID 5 /T /F"), [7, 6, 5], "children first");
        assert_eq!(ids("/PID 5 /F"), [5]);
        assert_eq!(ids("/IM node.exe /F"), [6, 5]);
        assert_eq!(ids("/IM no* /F"), [6, 5]);
        assert!(ids("/PID 77 /T").is_empty());
    }

    #[test]
    fn a_whole_tree_ends() {
        let mut c = usync_core::job::command("cmd.exe").args(["/d", "/c", "ping -n 60 127.0.0.1 >nul"]).spawn().unwrap();
        let id = c.id().to_string();
        let ping = || all().unwrap().into_iter().find(|p| p.parent == c.id());
        let begin = Instant::now();
        while ping().is_none() && begin.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let ping = ping().unwrap();
        assert_eq!(run(&words(&format!("/PID {id} /T"))), 1, "not without /F");
        assert_eq!(run(&words(&format!("/PID {id} /T /F"))), 0);
        c.wait().unwrap();
        // Windows takes a moment to clean up.
        let begin = Instant::now();
        while all().unwrap().iter().any(|p| p.id == ping.id && p.begin == ping.begin) {
            assert!(begin.elapsed() < Duration::from_secs(20), "its child still runs");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(run(&words(&format!("/PID {id} /T /F"))), MISSING);
    }
}

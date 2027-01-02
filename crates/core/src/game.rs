//! While someone plays, this PC belongs to the game. Work that can go to the other PC
//! goes there, and programming tools that go on here give way: they get the lowest
//! priority and what Windows calls efficiency mode. In a laptop the processor and the
//! graphics share one limit of power, so this also leaves more for the picture. They
//! are also the first ones to give memory back when it runs out.
//!
//! The game itself is never opened for more than its name, so nothing that looks for
//! cheats has a reason to mind.
use std::{
    collections::{HashMap, HashSet},
    mem::size_of,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
    System::{
        ProcessStatus::K32EmptyWorkingSet,
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
        Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ},
        Threading::*,
    },
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

const EVERY: Duration = Duration::from_secs(2);
/// Whoever looks at something else for a moment still plays.
const AWAY: Duration = Duration::from_secs(20);
/// With more of the memory in use than this, in percent, a game may have to wait for it.
const FULL: u32 = 85;
/// Tools that can take a whole processor and that nobody hears or sees in a game. Not
/// browsers, voice chat or anything that may record.
const TOOLS: &[&str] = &[
    "bun", "cargo", "cl", "clang", "clang-cl", "claude", "code", "cursor", "deno", "devenv", "dotnet", "esbuild", "git", "go", "idea64", "java", "link", "lld-link",
    "msbuild", "node", "pycharm64", "python", "rust-analyzer", "rustc", "rustdoc", "tsgo", "webstorm64", "windsurf",
];
/// Where Windows remembers which programs are games, for its own Game Mode.
const GAMES: &str = "System\\GameConfigStore\\Children";

static PLAYING: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);
static QUIET: Mutex<Quiet> = Mutex::new(Quiet(None));
static TAKEN: Mutex<Taken> = Mutex::new(Taken { count: 0, ms: 0 });

/// What the other PC has done instead of this one during the last game.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Taken {
    pub count: u32,
    pub ms: u64,
}

pub fn taken() -> Taken {
    *TAKEN.lock().unwrap()
}

/// The other PC has worked so long for this one. Counts only during a game.
pub fn took(ms: u64) {
    if playing() {
        let mut t = TAKEN.lock().unwrap();
        (t.count, t.ms) = (t.count + 1, t.ms + ms);
    }
}

/// Whether someone plays on this PC now and wants it to give way.
pub fn playing() -> bool {
    PLAYING.load(Ordering::Relaxed)
}

/// Looks for games as long as `wanted` says so. Never ends.
pub fn watch(wanted: impl Fn() -> bool + Send + 'static) {
    // For tests, which cannot start a game, and must leave other programs alone.
    let always = std::env::var_os("USYNC_PLAYING").is_some();
    std::thread::spawn(move || {
        let mut front = (0, false);
        let mut seen: Option<(Instant, u32)> = None;
        loop {
            if !wanted() {
                seen = None;
            } else if always {
                seen = Some((Instant::now(), 0));
            } else {
                let now = in_front();
                if now != front.0 {
                    front = (now, name(now).is_some_and(|n| is_game(&n, &games())));
                }
                if front.1 {
                    seen = Some((Instant::now(), now));
                }
            }
            seen = seen.filter(|(at, _)| at.elapsed() < AWAY);
            if !PLAYING.swap(seen.is_some(), Ordering::Relaxed) && seen.is_some() {
                *TAKEN.lock().unwrap() = Taken::default();
            }
            let mut quiet = QUIET.lock().unwrap();
            if STOPPED.load(Ordering::Relaxed) {
                return;
            }
            match seen {
                Some(_) if always => {}
                Some((_, game)) => {
                    quiet.ask(&processes(), game);
                    if memory_used() > FULL {
                        quiet.shrink();
                    }
                }
                None => quiet.0 = None,
            }
            drop(quiet);
            std::thread::sleep(EVERY);
        }
    });
}

/// Before this program ends, everything has to be as it was.
pub fn stop() {
    STOPPED.store(true, Ordering::Relaxed);
    QUIET.lock().unwrap().0 = None;
}

/// How much of the memory is in use, in percent.
fn memory_used() -> u32 {
    // SAFETY: zeros are valid, and the size is set.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) != 0 { m.dwMemoryLoad } else { 0 }
    }
}

/// The process whose window is in front.
fn in_front() -> u32 {
    let mut id = 0;
    // SAFETY: Windows checks the window, which may be none.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut id) };
    id
}

/// The program file of a process.
fn name(process: u32) -> Option<String> {
    // SAFETY: the handle is checked and closed, and the size matches the buffer.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if h.is_null() {
            return None;
        }
        let (mut buf, mut n) = ([0u16; 1024], 1024);
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n) != 0;
        CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..n as usize]))
    }
}

fn is_game(program: &str, games: &[String]) -> bool {
    games.iter().any(|g| g.to_lowercase() == program.to_lowercase())
}

/// Program files that Windows has recognized as games.
fn games() -> Vec<String> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let mut found = vec![];
    // SAFETY: every size matches its buffer, and the key is closed.
    unsafe {
        let mut key = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide(GAMES).as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return found;
        }
        for i in 0.. {
            let (mut child, mut n) = ([0u16; 256], 256);
            if RegEnumKeyExW(key, i, child.as_mut_ptr(), &mut n, null(), null_mut(), null_mut(), null_mut()) != 0 {
                break;
            }
            let mut path = [0u16; 1024];
            let mut bytes = size_of::<[u16; 1024]>() as u32;
            if RegGetValueW(key, child.as_ptr(), wide("MatchedExeFullPath").as_ptr(), RRF_RT_REG_SZ, null_mut(), path.as_mut_ptr().cast(), &mut bytes) == 0 {
                found.push(String::from_utf16_lossy(&path).trim_end_matches('\0').to_string());
            }
        }
        RegCloseKey(key);
    }
    found
}

fn is_tool(program: &str) -> bool {
    let program = program.to_lowercase();
    program.strip_suffix(".exe").is_some_and(|p| TOOLS.contains(&p))
}

struct Process {
    id: u32,
    parent: u32,
    tool: bool,
}

fn processes() -> Vec<Process> {
    let mut found = vec![];
    // SAFETY: zeros are valid for the entry, whose size is set, and the handle is closed.
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if all == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(all, &mut e);
        while more != 0 {
            let end = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            found.push(Process { id: e.th32ProcessID, parent: e.th32ParentProcessID, tool: is_tool(&String::from_utf16_lossy(&e.szExeFile[..end])) });
            more = Process32NextW(all, &mut e);
        }
        CloseHandle(all);
    }
    found
}

/// Processes that give way until this is dropped.
struct Quiet(Option<Held>);

struct Held {
    /// Those that were there when the game began.
    before: HashSet<u32>,
    /// `None` for those that are not ours to change. While we hold a process, Windows
    /// gives its number to no other, even after its end.
    all: HashMap<u32, Option<Slow>>,
}

impl Quiet {
    fn ask(&mut self, now: &[Process], game: u32) {
        let held = self.0.get_or_insert_with(|| Held { before: now.iter().map(|p| p.id).collect(), all: HashMap::new() });
        // One that has ended is still needed to recognize those that it has started.
        let needed: HashSet<u32> = now.iter().flat_map(|p| [p.id, p.parent]).collect();
        held.all.retain(|id, _| needed.contains(id));
        loop {
            let count = held.all.len();
            for p in now {
                // Windows passes a low priority on, to programs of any name. They have to
                // get the usual one afterwards too.
                let born = !held.before.contains(&p.id) && matches!(held.all.get(&p.parent), Some(Some(_)));
                let tool = p.tool && p.id != game;
                if (tool || born) && !held.all.contains_key(&p.id) {
                    held.all.insert(p.id, Slow::new(p.id, tool, born));
                }
            }
            // Their own children may have come earlier in the list.
            if held.all.len() == count {
                break;
            }
        }
        // A slow program may have started the game, or it was not in front until now.
        if let Some(g) = held.all.get_mut(&game) {
            *g = None;
        }
    }

    /// Each of them gives back what it does not use just now, but only once in a game,
    /// because it has to read again what it does need.
    fn shrink(&mut self) {
        for s in self.0.iter_mut().flat_map(|h| h.all.values_mut()).flatten().filter(|s| !s.small) {
            // SAFETY: we own the handle.
            unsafe { K32EmptyWorkingSet(s.process) };
            s.small = true;
        }
    }
}

struct Slow {
    process: HANDLE,
    /// What it gets back afterwards.
    before: Ease,
    /// Whether it has given memory back.
    small: bool,
}

// SAFETY: a process handle may be used from any thread.
unsafe impl Send for Slow {}

impl Slow {
    /// Only for a tool that nobody has slowed down or hurried before, or for a process
    /// that was `born` slow because of us.
    fn new(process: u32, tool: bool, born: bool) -> Option<Self> {
        // SAFETY: the handle is checked, and closed by `Drop`.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION | PROCESS_SET_QUOTA, 0, process);
            if h.is_null() {
                return None;
            }
            let ours = match GetPriorityClass(h) {
                NORMAL_PRIORITY_CLASS => tool,
                IDLE_PRIORITY_CLASS => born,
                _ => false,
            };
            if !ours || SetPriorityClass(h, IDLE_PRIORITY_CLASS) == 0 {
                CloseHandle(h);
                return None;
            }
            // One that was born slow has never had anything of its own.
            let before = if born { Ease::USUAL } else { Ease::of(h) };
            Ease::SLOW.set(h);
            Some(Self { process: h, before, small: false })
        }
    }
}

impl Drop for Slow {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe {
            self.before.set(self.process);
            SetPriorityClass(self.process, NORMAL_PRIORITY_CLASS);
            CloseHandle(self.process);
        }
    }
}

/// How much Windows spares a process: whether it runs slower and with less power, and how
/// early it loses memory. Old versions of Windows refuse some of this, and then only the
/// priority counts.
#[derive(Clone, Copy)]
struct Ease {
    control: u32,
    throttled: u32,
    memory: u32,
}

impl Ease {
    const USUAL: Self = Self { control: 0, throttled: 0, memory: MEMORY_PRIORITY_NORMAL };
    const SLOW: Self = Self { control: PROCESS_POWER_THROTTLING_EXECUTION_SPEED, throttled: PROCESS_POWER_THROTTLING_EXECUTION_SPEED, memory: MEMORY_PRIORITY_VERY_LOW };

    /// # Safety
    /// Needs a valid handle.
    unsafe fn of(process: HANDLE) -> Self {
        let mut s = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: 0, StateMask: 0 };
        let mut m = MEMORY_PRIORITY_INFORMATION { MemoryPriority: 0 };
        let power = GetProcessInformation(process, ProcessPowerThrottling, (&raw mut s).cast(), size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32) != 0;
        let memory = GetProcessInformation(process, ProcessMemoryPriority, (&raw mut m).cast(), size_of::<MEMORY_PRIORITY_INFORMATION>() as u32) != 0;
        Self {
            control: if power { s.ControlMask } else { 0 },
            throttled: if power { s.StateMask } else { 0 },
            memory: if memory { m.MemoryPriority } else { MEMORY_PRIORITY_NORMAL },
        }
    }

    /// # Safety
    /// Needs a valid handle.
    unsafe fn set(self, process: HANDLE) {
        let s = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: self.control, StateMask: self.throttled };
        SetProcessInformation(process, ProcessPowerThrottling, (&raw const s).cast(), size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32);
        let m = MEMORY_PRIORITY_INFORMATION { MemoryPriority: self.memory };
        SetProcessInformation(process, ProcessMemoryPriority, (&raw const m).cast(), size_of::<MEMORY_PRIORITY_INFORMATION>() as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::{io::AsRawHandle, process::CommandExt};

    #[test]
    fn games_and_tools_are_told_apart() {
        let games = ["C:\\Games\\Peak\\PEAK.exe".to_string()];
        assert!(is_game("c:\\games\\peak\\peak.exe", &games));
        assert!(!is_game("C:\\Games\\Other\\PEAK.exe", &games) && !is_game("", &games));
        assert!(is_tool("node.exe") && is_tool("Code.exe"));
        assert!(!is_tool("RobloxPlayerBeta.exe") && !is_tool("Discord.exe") && !is_tool("node"));
    }

    fn start(line: &str) -> std::process::Child {
        // This test may itself run while someone plays, or where everything has less memory
        // from the start, as on the servers of GitHub. Programs take that over.
        // SAFETY: this is our own process.
        unsafe { Ease::USUAL.set(GetCurrentProcess()) };
        crate::job::command("cmd.exe").args(["/d", "/c", line]).creation_flags(crate::job::no_window() | NORMAL_PRIORITY_CLASS).spawn().unwrap()
    }

    fn state(process: HANDLE) -> (u32, u32, u32) {
        let mut s = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: 0, StateMask: 0 };
        // SAFETY: the size matches, and whoever calls this holds the process.
        unsafe {
            assert!(GetProcessInformation(process, ProcessPowerThrottling, (&raw mut s).cast(), size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32) != 0);
            let mut m = MEMORY_PRIORITY_INFORMATION { MemoryPriority: 0 };
            assert!(GetProcessInformation(process, ProcessMemoryPriority, (&raw mut m).cast(), size_of::<MEMORY_PRIORITY_INFORMATION>() as u32) != 0);
            (GetPriorityClass(process), s.StateMask, m.MemoryPriority)
        }
    }

    const SLOW: (u32, u32, u32) = (IDLE_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_EXECUTION_SPEED, MEMORY_PRIORITY_VERY_LOW);
    const USUAL: (u32, u32, u32) = (NORMAL_PRIORITY_CLASS, 0, MEMORY_PRIORITY_NORMAL);
    const CHOSEN: (u32, u32, u32) = (ABOVE_NORMAL_PRIORITY_CLASS, 0, MEMORY_PRIORITY_NORMAL);

    #[test]
    fn a_program_gives_way_and_is_then_as_before() {
        let line = "ping -n 30 127.0.0.1 >nul";
        let (mut usual, mut chosen, mut game) = (start(line), start(line), start(line));
        // Someone has already decided about this one.
        // SAFETY: the process is held.
        unsafe { SetPriorityClass(chosen.as_raw_handle(), ABOVE_NORMAL_PRIORITY_CLASS) };
        let all = [&usual, &chosen, &game].map(|c| Process { id: c.id(), parent: 0, tool: true });
        let mut q = Quiet(None);
        for _ in 0..2 {
            q.ask(&all, game.id());
            assert_eq!([&usual, &chosen, &game].map(|c| state(c.as_raw_handle())), [SLOW, CHOSEN, USUAL]);
        }
        assert!((1..=100).contains(&memory_used()));
        let held = |q: &Quiet| q.0.iter().flat_map(|h| h.all.values()).flatten().map(|s| s.small).collect::<Vec<_>>();
        assert_eq!(held(&q), [false]);
        q.shrink();
        assert_eq!(held(&q), [true], "only what gives way, not the game or what someone has chosen");
        q.0 = None;
        assert_eq!([&usual, &chosen, &game].map(|c| state(c.as_raw_handle())), [USUAL, CHOSEN, USUAL]);
        for c in [&mut usual, &mut chosen, &mut game] {
            c.kill().unwrap();
        }
    }

    #[test]
    fn a_program_gets_back_exactly_what_it_had() {
        let mut lean = start("ping -n 30 127.0.0.1 >nul");
        let h = lean.as_raw_handle();
        // SAFETY: the process is held.
        unsafe { Ease { memory: MEMORY_PRIORITY_LOW, ..Ease::SLOW }.set(h) };
        let before = state(h);
        assert_eq!(before, (NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_EXECUTION_SPEED, MEMORY_PRIORITY_LOW));
        let mut q = Quiet(None);
        q.ask(&[Process { id: lean.id(), parent: 0, tool: true }], 0);
        assert_eq!(state(h), SLOW);
        q.0 = None;
        assert_eq!(state(h), before);
        lean.kill().unwrap();
    }

    #[test]
    fn a_game_is_never_slow() {
        let line = "ping -n 30 127.0.0.1 >nul";
        // Started by a tool that gives way, so it begins slow.
        let mut tool = start(line);
        let mut game = crate::job::command("cmd.exe").args(["/d", "/c", line]).creation_flags(crate::job::no_window() | IDLE_PRIORITY_CLASS).spawn().unwrap();
        let old = [Process { id: tool.id(), parent: 0, tool: true }];
        let all = [Process { id: game.id(), parent: tool.id(), tool: false }, Process { id: tool.id(), parent: 0, tool: true }];
        // It comes to the front at once, or only after a while.
        for later in [false, true] {
            // SAFETY: the process is held.
            unsafe { SetPriorityClass(game.as_raw_handle(), IDLE_PRIORITY_CLASS) };
            let mut q = Quiet(None);
            q.ask(&old, 0);
            if later {
                q.ask(&all, 0);
                assert_eq!(state(game.as_raw_handle()), SLOW);
            }
            for _ in 0..2 {
                q.ask(&all, game.id());
                assert_eq!([&tool, &game].map(|c| state(c.as_raw_handle())), [SLOW, USUAL]);
            }
            q.0 = None;
            assert_eq!([&tool, &game].map(|c| state(c.as_raw_handle())), [USUAL, USUAL]);
        }
        for c in [&mut tool, &mut game] {
            c.kill().unwrap();
        }
    }

    #[test]
    fn what_was_started_during_a_game_is_not_slow_for_ever() {
        // The first one ends before the last one is looked at.
        let mut first = start("ping -n 3 127.0.0.1 >nul & start /b ping -n 30 127.0.0.1 >nul");
        let id = first.id();
        let mine = |id: u32| processes().into_iter().filter(|p| p.parent == id).map(|p| p.id).collect::<Vec<_>>();
        let mut q = Quiet(None);
        let look = |q: &mut Quiet| {
            let now: Vec<Process> = processes().into_iter().map(|p| Process { tool: p.id == id, ..p }).collect();
            q.ask(&now.into_iter().filter(|p| p.id == id || p.parent == id).collect::<Vec<_>>(), 0);
        };
        look(&mut q);
        let before = mine(id);
        first.wait().unwrap();
        let last = *mine(id).iter().find(|p| !before.contains(p)).expect("it goes on alone");
        // SAFETY: the handle is checked and closed.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, 0, last);
            assert!(!h.is_null());
            assert_eq!(state(h).0, IDLE_PRIORITY_CLASS, "Windows passes it on");
            look(&mut q);
            assert_eq!(state(h), SLOW);
            q.0 = None;
            assert_eq!(state(h), USUAL);
            TerminateProcess(h, 0);
            CloseHandle(h);
        }
    }
}

use anyhow::{ensure, Result};
use std::{
    io::Error,
    mem::size_of,
    process::Stdio,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SetKernelObjectSecurity, DACL_SECURITY_INFORMATION,
    },
    System::{
        Console::{GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        JobObjects::*,
        Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED},
        Threading::{GetCurrentProcess, CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW},
    },
};

/// A command that does not open a black window when we have none ourselves.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new(program);
    c.creation_flags(no_window());
    c
}

/// Like [`command`], for programs that should go on when we end, for example a
/// browser.
pub fn detached(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new(program);
    c.creation_flags(no_window() | CREATE_BREAKAWAY_FROM_JOB);
    // Whoever reads our output waits until nobody can write to it any more. A program
    // that goes on must not get hold of it, neither as its own output nor by the way,
    // as Windows passes on every handle that allows it.
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: only changes a flag of our own handle, and fails if there is none.
        // Others that we start later still get it: Rust makes a copy for them.
        unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
    }
    c
}

/// Creation flags for [`command`], for callers that need further ones.
pub fn no_window() -> u32 {
    // SAFETY: no arguments.
    if unsafe { GetConsoleWindow() }.is_null() { CREATE_NO_WINDOW } else { 0 }
}

/// Makes Windows end all our child processes when this process ends for any
/// reason, including a crash.
pub fn end_children_with_us() -> Result<()> {
    let group = Group::with(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK, 0, 0)?;
    // SAFETY: the pseudo handle of this process is always valid.
    group.add(unsafe { GetCurrentProcess() })?;
    // Left open on purpose: Windows closes it when we exit, which ends the job.
    std::mem::forget(group);
    Ok(())
}

/// Other programs, even of the same account, may no longer look into a process
/// or change it. Used where a login is in its memory. `end` tells whether they
/// may still end it.
pub fn protect(process: HANDLE, end: bool) -> Result<()> {
    // Windows itself may do anything, the owner may only ask whether it runs.
    let rights = if end { "0x101001" } else { "0x101000" };
    let text: Vec<u16> = format!("D:P(A;;GA;;;SY)(A;;{rights};;;OW)").encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    // SAFETY: Windows allocates the descriptor, which we free after use.
    unsafe {
        let ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), SDDL_REVISION_1, &mut descriptor, null_mut()) != 0
            && SetKernelObjectSecurity(process, DACL_SECURITY_INFORMATION, descriptor) != 0;
        let e = Error::last_os_error();
        LocalFree(descriptor.cast());
        ensure!(ok, "protecting the process: {e}");
    }
    Ok(())
}

pub fn protect_us(end: bool) -> Result<()> {
    // SAFETY: the pseudo handle of this process is always valid.
    protect(unsafe { GetCurrentProcess() }, end)
}

/// A set of processes, with everything they start, that ends when dropped.
pub struct Group(HANDLE);

// SAFETY: a job handle may be used from any thread.
unsafe impl Send for Group {}
unsafe impl Sync for Group {}

impl Group {
    pub fn new() -> Result<Self> {
        Self::with(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0, 0)
    }

    /// Cannot take more memory than this together, nor start endless processes.
    /// A command that wants more fails, and the PC stays usable.
    pub fn limited(memory: usize, processes: u32) -> Result<Self> {
        let flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_JOB_MEMORY | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        Self::with(flags, memory, processes)
    }

    fn with(flags: JOB_OBJECT_LIMIT, memory: usize, processes: u32) -> Result<Self> {
        // SAFETY: plain Win32 calls with valid arguments.
        unsafe {
            let job = CreateJobObjectW(null(), null());
            ensure!(!job.is_null(), "creating a job object: {}", Error::last_os_error());
            let group = Self(job);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = flags;
            info.BasicLimitInformation.ActiveProcessLimit = processes;
            info.JobMemoryLimit = memory;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            ensure!(ok != 0, "configuring the job object: {}", Error::last_os_error());
            Ok(group)
        }
    }

    pub fn add(&self, process: HANDLE) -> Result<()> {
        // SAFETY: Windows checks both handles.
        let ok = unsafe { AssignProcessToJobObject(self.0, process) };
        ensure!(ok != 0, "joining the job object: {}", Error::last_os_error());
        Ok(())
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe { CloseHandle(self.0) };
    }
}

/// Keeps the PC from going to sleep by itself while `wanted` says so.
pub fn stay_awake_while(wanted: impl Fn() -> bool + Send + 'static) {
    std::thread::spawn(move || loop {
        let flags = if wanted() { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
        // SAFETY: a plain Win32 call without pointers.
        unsafe { SetThreadExecutionState(flags) };
        std::thread::sleep(std::time::Duration::from_secs(5));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::windows::io::AsRawHandle,
        process::Stdio,
    };
    use windows_sys::Win32::Security::{AdjustTokenPrivileges, TOKEN_ADJUST_PRIVILEGES};
    use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_READ};

    #[test]
    fn nobody_looks_into_a_protected_process() {
        // An administrator who debugs programs could look into all of them.
        // SAFETY: the token is checked and closed.
        unsafe {
            let mut token = null_mut();
            assert!(OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) != 0);
            assert!(AdjustTokenPrivileges(token, 1, null(), 0, null_mut(), null_mut()) != 0);
            CloseHandle(token);
        }
        let mut c = command("cmd.exe").args(["/d", "/c", "ping -n 30 127.0.0.1 >nul"]).spawn().unwrap();
        // SAFETY: every handle is checked and closed.
        let may = |what| unsafe {
            let h = OpenProcess(what, 0, c.id());
            !h.is_null() && CloseHandle(h) != 0
        };
        assert!(may(PROCESS_VM_READ));
        protect(c.as_raw_handle(), true).unwrap();
        assert!(!may(PROCESS_VM_READ) && may(PROCESS_QUERY_LIMITED_INFORMATION) && may(PROCESS_TERMINATE));
        protect(c.as_raw_handle(), false).unwrap();
        assert!(!may(PROCESS_VM_READ) && may(PROCESS_QUERY_LIMITED_INFORMATION) && !may(PROCESS_TERMINATE));
        // We have started it and still hold it.
        c.kill().unwrap();
    }

    #[test]
    fn groups_in_a_group_share_its_memory() {
        const ASK: &str = "USYNC_TEST_SHARE";
        if std::env::var_os(ASK).is_some() {
            let _ = std::io::stdin().read(&mut [0]);
            let mut much = Vec::<u8>::new();
            if std::hint::black_box(&mut much).try_reserve_exact(300 << 20).is_err() {
                std::process::exit(7);
            }
            std::io::stdout().write_all(b"<got>").unwrap();
            std::io::stdout().flush().unwrap();
            // Keeps it until nobody needs it any more.
            let _ = std::io::stdin().read(&mut [0]);
            std::process::exit(0);
        }
        let all = Group::limited(500 << 20, 20).unwrap();
        let start = || {
            let me = ["job::tests::groups_in_a_group_share_its_memory", "--exact"];
            let mut c = command(std::env::current_exe().unwrap()).args(me).env(ASK, "1").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            let own = Group::limited(500 << 20, 10).unwrap();
            all.add(c.as_raw_handle()).unwrap();
            own.add(c.as_raw_handle()).unwrap();
            c.stdin.as_mut().unwrap().write_all(b"x").unwrap();
            (c, own)
        };
        let (mut first, own) = start();
        let mut said = vec![];
        let mut out = first.stdout.take().unwrap();
        while !said.ends_with(b"<got>") {
            let mut b = [0];
            assert_eq!(out.read(&mut b).unwrap(), 1, "the first one got nothing");
            said.push(b[0]);
        }
        let (mut second, _own) = start();
        assert_eq!(second.wait().unwrap().code(), Some(7), "both together took more than allowed");
        // The one group ends without the other.
        drop(own);
        first.wait().unwrap();
        let (mut third, _own) = start();
        drop(third.stdin.take());
        assert_eq!(third.wait().unwrap().code(), Some(0), "the memory did not come back");
    }

    #[test]
    fn a_group_cannot_take_more_memory_than_allowed() {
        const ASK: &str = "USYNC_TEST_MEMORY";
        if std::env::var_os(ASK).is_some() {
            // Begins only once it is in the group.
            let _ = std::io::stdin().read(&mut [0]);
            let mut much = Vec::<u8>::new();
            let got = std::hint::black_box(&mut much).try_reserve_exact(300 << 20).is_ok();
            std::process::exit(if got { 0 } else { 7 });
        }
        for (limit, code) in [(100 << 20, 7), (1 << 30, 0)] {
            let me = ["job::tests::a_group_cannot_take_more_memory_than_allowed", "--exact"];
            let mut c = command(std::env::current_exe().unwrap()).args(me).env(ASK, "1").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
            let group = Group::limited(limit, 10).unwrap();
            group.add(c.as_raw_handle()).unwrap();
            c.stdin.take().unwrap().write_all(b"x").unwrap();
            assert_eq!(c.wait().unwrap().code(), Some(code), "limit {limit}");
        }
    }
}

use anyhow::{ensure, Result};
use std::{io::Error, mem::size_of, ptr::null};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::{
        Console::GetConsoleWindow,
        JobObjects::*,
        Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED},
        Threading::{GetCurrentProcess, CREATE_NO_WINDOW},
    },
};

/// A command that does not open a black window when we have none ourselves.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new(program);
    c.creation_flags(no_window());
    c
}

/// Creation flags for [`command`], for callers that need further ones.
pub fn no_window() -> u32 {
    // SAFETY: no arguments.
    if unsafe { GetConsoleWindow() }.is_null() { CREATE_NO_WINDOW } else { 0 }
}

/// Makes Windows end all our child processes when this process ends for any
/// reason, including a crash, so that no engine keeps gigabytes of memory.
pub fn end_children_with_us() -> Result<()> {
    let group = Group::new()?;
    // SAFETY: the pseudo handle of this process is always valid.
    group.add(unsafe { GetCurrentProcess() })?;
    // Left open on purpose: Windows closes it when we exit, which ends the job.
    std::mem::forget(group);
    Ok(())
}

/// A set of processes, with everything they start, that ends when dropped.
pub struct Group(HANDLE);

// SAFETY: a job handle may be used from any thread.
unsafe impl Send for Group {}
unsafe impl Sync for Group {}

impl Group {
    pub fn new() -> Result<Self> {
        // SAFETY: plain Win32 calls with valid arguments.
        unsafe {
            let job = CreateJobObjectW(null(), null());
            ensure!(!job.is_null(), "creating a job object: {}", Error::last_os_error());
            let group = Self(job);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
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

/// Keeps the PC from going to sleep by itself while this process runs. The
/// screen may still turn off.
pub fn stay_awake() {
    // The request belongs to a thread, so it needs one that never ends.
    std::thread::spawn(|| {
        // SAFETY: a plain Win32 call without pointers.
        if unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) } == 0 {
            eprintln!("cannot keep this PC awake");
        }
        loop {
            std::thread::park();
        }
    });
}

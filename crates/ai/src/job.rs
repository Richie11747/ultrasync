use anyhow::{ensure, Result};
use std::{io::Error, mem::size_of, ptr::null};
use windows_sys::Win32::System::{
    JobObjects::*,
    Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED},
    Threading::GetCurrentProcess,
};

/// Makes Windows end all our child processes when this process ends for any
/// reason, including a crash, so that no engine keeps gigabytes of memory.
pub fn end_children_with_us() -> Result<()> {
    // SAFETY: plain Win32 calls with valid arguments. The handle is left open
    // on purpose: Windows closes it when we exit, which ends the job.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        ensure!(!job.is_null(), "creating a job object: {}", Error::last_os_error());
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        ensure!(ok != 0, "configuring the job object: {}", Error::last_os_error());
        let ok = AssignProcessToJobObject(job, GetCurrentProcess());
        ensure!(ok != 0, "joining the job object: {}", Error::last_os_error());
    }
    Ok(())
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

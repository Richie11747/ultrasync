//! Runs a command under nearly the same limits as the worker service, but
//! without administrator rights: it can write only to the given folder and has
//! no privileges. What it can read is still decided by your account.
//!
//!   cargo run --example as_worker -- <folder> <command line>
//!
//! With the variable USYNC_PASS it may pass through closed folders, as the worker
//! may once all files of people are closed, see `lock.rs`.
//!
//! Programs that talk to each other need USYNC_PIPES here: pipes belong to whoever
//! made them, and that is your account, not the worker's as in the real service. With
//! it the command can also write wherever you can.
use std::{env, ffi::OsStr, io::Error, os::windows::ffi::OsStrExt, path::Path, process::Command, ptr::{null, null_mut}};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW},
        CreateRestrictedToken, GetSecurityDescriptorDacl, GetTokenInformation, LookupPrivilegeValueW, SetKernelObjectSecurity, SetTokenInformation, TokenDefaultDacl, TokenLogonSid, TokenPrivileges, PSID,
        DACL_SECURITY_INFORMATION, SID_AND_ATTRIBUTES, TOKEN_ALL_ACCESS, TOKEN_DEFAULT_DACL, TOKEN_GROUPS, TOKEN_PRIVILEGES, WRITE_RESTRICTED, LUID_AND_ATTRIBUTES, SE_CHANGE_NOTIFY_NAME,
    },
    System::Threading::{
        CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, INFINITE,
        PROCESS_INFORMATION, STARTUPINFOW,
    },
};

/// `sc showsid UltraSyncWork`
const WORKER: &str = "S-1-5-80-3174783820-2874406228-886105376-3357129184-3794655333";

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

fn check(ok: i32, what: &str) {
    assert!(ok != 0, "{what}: {}", Error::last_os_error());
}

unsafe fn sid(text: &str) -> PSID {
    let mut s = null_mut();
    check(ConvertStringSidToSidW(wide(text).as_ptr(), &mut s), text);
    s
}

unsafe fn token() -> HANDLE {
    let mut own = null_mut();
    check(OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own), "own token");
    let mut buf = vec![0u64; 64];
    let mut size = (buf.len() * 8) as u32;
    check(GetTokenInformation(own, TokenLogonSid, buf.as_mut_ptr().cast(), size, &mut size), "logon");
    let logon = (*buf.as_ptr().cast::<TOKEN_GROUPS>()).Groups[0].Sid;
    // The same four that Windows gives a service with a restricted SID.
    let mut only = vec![sid(WORKER), sid("S-1-1-0"), logon, sid("S-1-5-33")];
    if env::var_os("USYNC_PIPES").is_some() {
        only.push(sid(&usync_core::account::own().unwrap()));
    }
    let only: Vec<_> = only.into_iter().map(|s| SID_AND_ATTRIBUTES { Sid: s, Attributes: 0 }).collect();
    let mut all = vec![0u64; 512];
    let mut size = (all.len() * 8) as u32;
    check(GetTokenInformation(own, TokenPrivileges, all.as_mut_ptr().cast(), size, &mut size), "privileges");
    let all = all.as_mut_ptr().cast::<TOKEN_PRIVILEGES>();
    if env::var_os("USYNC_PASS").is_some() {
        let mut pass = std::mem::zeroed();
        check(LookupPrivilegeValueW(null(), SE_CHANGE_NOTIFY_NAME, &mut pass), "the right to pass");
        let entries = (&raw mut (*all).Privileges).cast::<LUID_AND_ATTRIBUTES>();
        // The last one takes its place in the list of what is given up.
        let last = (*all).PrivilegeCount as usize - 1;
        let at = (0..=last).find(|i| (*entries.add(*i)).Luid.LowPart == pass.LowPart).expect("everyone has it");
        *entries.add(at) = *entries.add(last);
        (*all).PrivilegeCount -= 1;
    }
    let mut t = null_mut();
    let ok = CreateRestrictedToken(own, WRITE_RESTRICTED, 0, null(), (*all).PrivilegeCount, (&raw const (*all).Privileges).cast(), only.len() as u32, only.as_ptr(), &mut t);
    check(ok, "restricted token");
    // For a real service, its account is in the default permissions.
    let mut d = null_mut();
    let text = wide(format!("D:(A;;GA;;;SY)(A;;GA;;;{WORKER})(A;;GA;;;{})", usync_core::account::own().unwrap()));
    check(ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), 1, &mut d, null_mut()), "permissions");
    let (mut has, mut by_default, mut acl) = (0, 0, null_mut());
    check(GetSecurityDescriptorDacl(d, &mut has, &mut acl, &mut by_default), "permissions");
    // Without this, the process could not open its own token.
    check(SetKernelObjectSecurity(t, DACL_SECURITY_INFORMATION, d), "permissions of the token");
    let dacl = TOKEN_DEFAULT_DACL { DefaultDacl: acl };
    check(SetTokenInformation(t, TokenDefaultDacl, (&raw const dacl).cast(), size_of::<TOKEN_DEFAULT_DACL>() as u32), "default permissions");
    CloseHandle(own);
    t
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args[0] == "inside" {
        println!("privileges: {:?}", usync_service::limits::privileges());
        let mut c = Command::new("cmd.exe");
        std::os::windows::process::CommandExt::raw_arg(c.args(["/d", "/s", "/c"]), format!("\"{}\"", args[1..].join(" ")));
        std::process::exit(c.status().unwrap().code().unwrap_or(1));
    }
    let dir = Path::new(&args[0]);
    let me = usync_core::account::own().unwrap();
    usync_service::limits::set_permissions(dir, &format!("D:(A;OICI;FA;;;SY)(A;OICI;FA;;;{me})(A;OICI;FA;;;{WORKER})")).unwrap();
    let exe = env::current_exe().unwrap();
    let mut line = wide(format!("\"{}\" inside {}", exe.display(), args[1..].join(" ")));
    // SAFETY: a test tool; every result is checked and all buffers outlive the calls.
    let code = unsafe {
        let t = token();
        let mut start: STARTUPINFOW = std::mem::zeroed();
        start.cb = size_of::<STARTUPINFOW>() as u32;
        let mut p: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessAsUserW(t, null(), line.as_mut_ptr(), null(), null(), 1, CREATE_UNICODE_ENVIRONMENT, null(), wide(dir).as_ptr(), &start, &mut p);
        check(ok, "starting");
        WaitForSingleObject(p.hProcess, INFINITE);
        let mut code = 1;
        GetExitCodeProcess(p.hProcess, &mut code);
        code
    };
    std::process::exit(code as i32);
}

//! What the commands of other PCs must not be able to do. Windows enforces it.
use anyhow::{ensure, Context, Result};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::Error,
    os::windows::{ffi::{OsStrExt, OsStringExt}, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use usync_core::{account, paths};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree, HANDLE, INVALID_HANDLE_VALUE, LUID},
    Security::{
        AdjustTokenPrivileges,
        Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW,
            SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        GetFileSecurityW, GetKernelObjectSecurity, GetSecurityDescriptorDacl, GetTokenInformation, LookupPrivilegeValueW, SetFileSecurityW, SetKernelObjectSecurity,
        TokenPrivileges, DACL_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SE_BACKUP_NAME, SE_CHANGE_NOTIFY_NAME, SE_PRIVILEGE_ENABLED, SE_PRIVILEGE_REMOVED,
        SE_RESTORE_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    },
    Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, GetDriveTypeW, GetLogicalDrives, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    },
    System::{
        ProcessStatus::EnumProcesses,
        Registry::{RegGetValueW, RegUnLoadKeyW, HKEY_LOCAL_MACHINE, HKEY_USERS, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ},
        Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, TerminateProcess, PROCESS_TERMINATE},
    },
    UI::Shell::DeleteProfileW,
};

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// Gives up every privilege of this process, for good and for everything it
/// starts. Among them is the right to act as someone who connects to us, a
/// usual way to become administrator. With `pass`, only the right to pass
/// through folders that may not be read stays.
pub fn drop_privileges(pass: bool) -> Result<()> {
    // SAFETY: the buffer is large enough and aligned for the structure, whose
    // entries Windows itself has written.
    unsafe {
        let mut token = null_mut();
        ensure!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES, &mut token) != 0, "opening the token: {}", Error::last_os_error());
        let mut kept = LUID { LowPart: 0, HighPart: 0 };
        let mut buf = vec![0u64; 512];
        let mut size = (buf.len() * 8) as u32;
        let mut ok = LookupPrivilegeValueW(null(), SE_CHANGE_NOTIFY_NAME, &mut kept) != 0
            && GetTokenInformation(token, TokenPrivileges, buf.as_mut_ptr().cast(), size, &mut size) != 0;
        if ok {
            let all = buf.as_mut_ptr().cast::<TOKEN_PRIVILEGES>();
            let first = (&raw mut (*all).Privileges).cast::<LUID_AND_ATTRIBUTES>();
            for i in 0..(*all).PrivilegeCount as usize {
                let one = &mut *first.add(i);
                if !(pass && (one.Luid.LowPart, one.Luid.HighPart) == (kept.LowPart, kept.HighPart)) {
                    one.Attributes = SE_PRIVILEGE_REMOVED;
                }
            }
            ok = AdjustTokenPrivileges(token, 0, all, 0, null_mut(), null_mut()) != 0;
        }
        let e = Error::last_os_error();
        CloseHandle(token);
        ensure!(ok, "giving up privileges: {e}");
    }
    ensure!(privileges()? <= u32::from(pass), "Windows kept some privileges");
    Ok(())
}

/// How many privileges this process has.
pub fn privileges() -> Result<u32> {
    // SAFETY: the pseudo handle of this process is always valid.
    unsafe { privileges_of(GetCurrentProcess()) }
}

/// How many privileges a process has.
///
/// # Safety
/// The handle must be valid.
unsafe fn privileges_of(process: HANDLE) -> Result<u32> {
    // SAFETY: as above, and only the number at the start is read.
    unsafe {
        let mut token = null_mut();
        ensure!(OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0, "opening the token: {}", Error::last_os_error());
        let mut buf = vec![0u64; 512];
        let mut size = (buf.len() * 8) as u32;
        let ok = GetTokenInformation(token, TokenPrivileges, buf.as_mut_ptr().cast(), size, &mut size) != 0;
        CloseHandle(token);
        ensure!(ok, "reading privileges: {}", Error::last_os_error());
        Ok((*buf.as_ptr().cast::<TOKEN_PRIVILEGES>()).PrivilegeCount)
    }
}

/// Calls `f` with permissions given as text, for example `D:(A;OICI;FA;;;SY)`.
fn with_permissions<T>(sddl: &str, f: impl FnOnce(PSECURITY_DESCRIPTOR) -> T) -> Result<T> {
    let mut descriptor = null_mut();
    // SAFETY: Windows allocates the descriptor, which lives until we free it.
    unsafe {
        let ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(sddl).as_ptr(), SDDL_REVISION_1, &mut descriptor, null_mut());
        ensure!(ok != 0, "bad permissions {sddl}: {}", Error::last_os_error());
        let r = f(descriptor);
        LocalFree(descriptor.cast());
        Ok(r)
    }
}

/// Sets who may do what in a folder and everything in it. Nothing is taken over
/// from the folder above.
pub fn set_permissions(path: &Path, sddl: &str) -> Result<()> {
    // SAFETY: the list belongs to the descriptor, which is valid here.
    let code = with_permissions(sddl, |d| unsafe {
        let (mut present, mut by_default, mut list) = (0, 0, null_mut());
        GetSecurityDescriptorDacl(d, &mut present, &mut list, &mut by_default);
        let what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        // An empty list would lock everyone out, and none would let everyone in.
        if list.is_null() { 87 } else { SetNamedSecurityInfoW(wide(path).as_ptr(), SE_FILE_OBJECT, what, null_mut(), null_mut(), list, null()) }
    })?;
    ensure!(code == 0, "setting permissions of {}: {}", path.display(), Error::from_raw_os_error(code as i32));
    Ok(())
}

/// Turns on privileges that administrators have, but do not use by default.
fn use_privileges(names: &[*const u16]) -> Result<()> {
    // SAFETY: the structure holds exactly one entry, and the token is closed.
    unsafe {
        let mut token = null_mut();
        ensure!(OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) != 0, "opening the token: {}", Error::last_os_error());
        for name in names {
            let mut one = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: LUID { LowPart: 0, HighPart: 0 }, Attributes: SE_PRIVILEGE_ENABLED }] };
            let _ = LookupPrivilegeValueW(null(), *name, &mut one.Privileges[0].Luid) != 0 && AdjustTokenPrivileges(token, 0, &one, 0, null_mut(), null_mut()) != 0;
        }
        CloseHandle(token);
    }
    Ok(())
}

/// Lets an administrator change permissions everywhere, whatever they say. Tests
/// run without these rights, and then their own files are enough.
pub fn pass_everywhere() -> Result<()> {
    use_privileges(&[SE_RESTORE_NAME, SE_BACKUP_NAME])
}

/// Changes the permissions of one file or folder itself. `f` gets the old ones and
/// returns the new ones, or `None` when they are fine.
pub fn change_permissions(path: &Path, f: impl FnOnce(&str) -> Result<Option<String>>) -> Result<()> {
    // SAFETY: the handle is checked and closed, and the buffer has the size that we pass.
    unsafe {
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let h = CreateFileW(wide(path).as_ptr(), READ_CONTROL | WRITE_DAC, share, null(), OPEN_EXISTING, flags, null_mut());
        ensure!(h != INVALID_HANDLE_VALUE, "opening: {}", Error::last_os_error());
        let change = || -> Result<()> {
            let mut buf = vec![0u64; 8192];
            let mut needed = 0;
            let ok = GetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed);
            ensure!(ok != 0, "reading permissions: {}", Error::last_os_error());
            let Some(new) = f(&as_text(buf.as_mut_ptr().cast(), DACL_SECURITY_INFORMATION)?)? else { return Ok(()) };
            let e = with_permissions(&keeping_flags(&new), |d| (SetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION, d) == 0).then(Error::last_os_error))?;
            e.map_or(Ok(()), |e| Err(e).context("setting permissions"))
        };
        let r = change();
        CloseHandle(h);
        r
    }
}

/// Without asking for it, Windows would forget that some were taken over from above.
fn keeping_flags(sddl: &str) -> String {
    let (flags, list) = sddl.split_at(sddl.find('(').unwrap_or(sddl.len()));
    format!("{}{list}", flags.replace("AI", "ARAI"))
}

/// Opens a folder for administrators that is to be removed, with everything in
/// it. A command may have locked its files even for them. Links are changed
/// themselves, never what they lead to.
pub fn take_over(path: &Path) -> Result<()> {
    use_privileges(&[SE_RESTORE_NAME, SE_BACKUP_NAME])?;
    let mut todo = vec![path.to_path_buf()];
    while let Some(p) = todo.pop() {
        // SAFETY: the handle is checked and closed, the descriptor valid during the call.
        let e = with_permissions("O:BAD:P(A;;FA;;;BA)(A;;FA;;;SY)", |d| unsafe {
            let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
            let h = CreateFileW(wide(&p).as_ptr(), WRITE_DAC | WRITE_OWNER, share, null(), OPEN_EXISTING, flags, null_mut());
            if h == INVALID_HANDLE_VALUE {
                return Some(Error::last_os_error());
            }
            let ok = SetKernelObjectSecurity(h, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, d) != 0;
            let e = Error::last_os_error();
            CloseHandle(h);
            (!ok).then_some(e)
        })?;
        if let Some(e) = e {
            eprintln!("taking over {}: {e}", p.display());
        }
        // A link is not a folder here.
        if fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            todo.extend(fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
        }
    }
    Ok(())
}

/// The profile that Windows has made for the account of a service.
fn profile(account: &str) -> Option<PathBuf> {
    let key = format!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList\\{account}");
    machine_text(&key, "ProfileImagePath").map(PathBuf::from)
}

/// Who still has something open in the part of the registry of this account:
/// numbers of processes and what they have open. Empty if Windows does not say.
pub fn holders(account: &str) -> Vec<(u32, String)> {
    #[repr(C)]
    struct Text {
        bytes: u16,
        room: u16,
        text: *const u16,
    }
    #[repr(C)]
    struct Object {
        size: u32,
        root: HANDLE,
        name: *const Text,
        attributes: u32,
        security: *const u8,
        quality: *const u8,
    }
    #[repr(C)]
    struct Open {
        process: usize,
        name: Text,
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    extern "system" {
        fn NtQueryOpenSubKeysEx(key: *const Object, size: u32, buffer: *mut u64, needed: *mut u32) -> i32;
    }
    if use_privileges(&[SE_RESTORE_NAME]).is_err() {
        return vec![];
    }
    let path: Vec<u16> = format!("\\REGISTRY\\USER\\{account}").encode_utf16().collect();
    let name = Text { bytes: (path.len() * 2) as u16, room: (path.len() * 2) as u16, text: path.as_ptr() };
    let key = Object { size: size_of::<Object>() as u32, root: null_mut(), name: &name, attributes: 0x40, security: null(), quality: null() };
    let mut buf = vec![0u64; 32 * 1024];
    let mut needed = 0;
    // SAFETY: the structures are complete and the size is that of the buffer,
    // which is aligned for the entries. Windows writes a count, then as many
    // entries, and their texts into the same buffer.
    unsafe {
        if NtQueryOpenSubKeysEx(&key, (buf.len() * 8) as u32, buf.as_mut_ptr(), &mut needed) < 0 {
            return vec![];
        }
        let all = std::slice::from_raw_parts(buf.as_ptr().add(1).cast::<Open>(), *buf.as_ptr().cast::<u32>() as usize);
        let text = |t: &Text| if t.text.is_null() { String::new() } else { String::from_utf16_lossy(std::slice::from_raw_parts(t.text, t.bytes as usize / 2)) };
        all.iter().map(|o| (o.process as u32, text(&o.name))).collect()
    }
}

/// Removes it. Windows lets go of it only some time after the service has ended.
/// False if some other program does not let go of it at all.
pub fn remove_profile(account: &str) -> Result<bool> {
    let sid = wide(account);
    let mut error = None;
    for i in 0..20 {
        let Some(folder) = profile(account) else { return Ok(true) };
        // SAFETY: the texts end with a zero, the others may be missing.
        let gone = unsafe { DeleteProfileW(sid.as_ptr(), null(), null()) } != 0;
        if !gone {
            error = Some((Error::last_os_error(), folder));
            // Someone still has its part of the registry open.
            if i == 10 {
                use_privileges(&[SE_RESTORE_NAME, SE_BACKUP_NAME])?;
                for part in [format!("{account}_Classes"), account.into()] {
                    // SAFETY: the text ends with a zero.
                    unsafe { RegUnLoadKeyW(HKEY_USERS, wide(part).as_ptr()) };
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    let (e, folder) = error.context("the profile comes back again and again")?;
    println!("the profile {} is in use: {e}", folder.display());
    for (id, key) in holders(account) {
        println!("  by the process {id}: {key}");
    }
    Ok(false)
}

/// Creates a folder that is closed from its first moment.
pub fn create_closed(path: &Path, sddl: &str) -> Result<()> {
    // SAFETY: the structure is complete, and the descriptor valid during the call.
    let e = with_permissions(sddl, |d| unsafe {
        let a = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: d, bInheritHandle: 0 };
        (CreateDirectoryW(wide(path).as_ptr(), &a) == 0).then(Error::last_os_error)
    })?;
    e.map_or(Ok(()), |e| Err(e).with_context(|| format!("creating {}", path.display())))
}

/// Whether an administrator or Windows itself owns this, and it leads nowhere else.
pub fn made_by_administrator(path: &Path) -> Result<bool> {
    let owner = describe(path, OWNER_SECURITY_INFORMATION)?;
    Ok(["O:BA", "O:SY"].contains(&owner.as_str()) && !fs::symlink_metadata(path)?.file_type().is_symlink())
}

/// Permissions of one file or folder, as text.
pub fn permissions(path: &Path) -> Result<String> {
    describe(path, DACL_SECURITY_INFORMATION)
}

fn describe(path: &Path, what: u32) -> Result<String> {
    // SAFETY: the buffer has the size that we pass, and the text ends with a zero.
    unsafe {
        let mut buf = vec![0u64; 8192];
        let mut needed = 0;
        let ok = GetFileSecurityW(wide(path).as_ptr(), what, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut needed);
        ensure!(ok != 0, "reading permissions of {}: {}", path.display(), Error::last_os_error());
        as_text(buf.as_mut_ptr().cast(), what)
    }
}

/// # Safety
/// The descriptor must be valid.
unsafe fn as_text(descriptor: PSECURITY_DESCRIPTOR, what: u32) -> Result<String> {
    // SAFETY: as above, and the text ends with a zero.
    unsafe {
        let mut text = null_mut();
        let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(descriptor, SDDL_REVISION_1, what, &mut text, null_mut());
        ensure!(ok != 0, "reading permissions: {}", Error::last_os_error());
        let len = (0..).take_while(|i| *text.add(*i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(s)
    }
}

/// Changes only the thing itself, not what is in it. A whole disk would take long.
fn set_only_here(path: &Path, sddl: &str) -> Result<()> {
    // SAFETY: the descriptor is valid during the call.
    let e = with_permissions(&keeping_flags(sddl), |d| unsafe { (SetFileSecurityW(wide(path).as_ptr(), DACL_SECURITY_INFORMATION, d) == 0).then(Error::last_os_error) })?;
    e.map_or(Ok(()), |e| Err(e).with_context(|| format!("setting permissions of {}", path.display())))
}

fn denial(account: &str) -> String {
    format!("(D;;FA;;;{account})")
}

/// Keeps an account out of a folder. An account that may not pass through such
/// folders, see [`drop_privileges`], then reaches nothing below it either.
pub fn keep_out(path: &Path, account: &str) -> Result<()> {
    let (old, denial) = (permissions(path)?, denial(account));
    // It may also be the one of [`crate::lock`], which holds for everything below.
    if old.contains(&denial) || crate::lock::refuses(&old, account, true) {
        return Ok(());
    }
    // The first entry that fits decides, so denials have to be at the start.
    let at = old.find('(').with_context(|| format!("{} is open to everyone", path.display()))?;
    set_only_here(path, &format!("{}{denial}{}", &old[..at], &old[at..]))
}

pub fn let_in(path: &Path, account: &str) -> Result<()> {
    let (old, denial) = (permissions(path)?, denial(account));
    if old.contains(&denial) { set_only_here(path, &old.replace(&denial, "")) } else { Ok(()) }
}

const REMOTE: u32 = 4;
const CD: u32 = 5;
const NOT_THERE: [u32; 2] = [0, 1];

/// Disks except the one with Windows, with their kind.
fn other_disks() -> Vec<(PathBuf, u32)> {
    let windows = paths::windows().and_then(|p| p.to_string_lossy().chars().next()).unwrap_or('C').to_ascii_uppercase();
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    let letters = (0..26).filter(|i| mask >> i & 1 == 1).map(|i| char::from(b'A' + i as u8)).filter(|l| *l != windows);
    let with_kind = |l| {
        let p = PathBuf::from(format!("{l}:\\"));
        // SAFETY: the text ends with a zero.
        let kind = unsafe { GetDriveTypeW(wide(&p).as_ptr()) };
        (p, kind)
    };
    letters.map(with_kind).filter(|(_, kind)| *kind != CD && !NOT_THERE.contains(kind)).collect()
}

/// Other disks of this PC. Permissions of one that belongs to another PC are not ours
/// to change.
pub fn own_disks() -> Vec<PathBuf> {
    other_disks().into_iter().filter(|(_, kind)| *kind != REMOTE).map(|(p, _)| p).collect()
}

/// Where people keep their files: other disks, and everything on this one next
/// to Windows and programs. That includes `C:\Users`.
pub fn private() -> Vec<PathBuf> {
    const HIDDEN_SYSTEM: u32 = 0x2 | 0x4;
    const LINK: u32 = 0x400;
    let mut list = own_disks();
    let root = paths::windows().and_then(|w| Some(w.parent()?.to_path_buf())).unwrap_or_else(|| "C:\\".into());
    for e in fs::read_dir(root).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_lowercase();
        let of_windows = e.metadata().map_or(true, |m| m.file_attributes() & HIDDEN_SYSTEM == HIDDEN_SYSTEM || m.file_attributes() & LINK != 0);
        if !of_windows && !["windows", "program files", "program files (x86)", "programdata"].contains(&name.as_str()) {
            list.push(e.path());
        }
    }
    list
}

/// Closes everything private to an account. What cannot be closed, for example
/// a disk without permissions, is only noted: see [`open_disk`].
pub fn close_private(account: &str) {
    for p in private() {
        if let Err(e) = keep_out(&p, account) {
            eprintln!("{e:#}");
        }
    }
}

pub fn open_private(account: &str) {
    for p in private() {
        if let Err(e) = let_in(&p, account) {
            eprintln!("{e:#}");
        }
    }
}

/// A disk that commands could read now, although they should not. Usually one
/// that was connected later, or that knows no permissions, such as a USB stick.
pub fn open_disk() -> Option<PathBuf> {
    other_disks().into_iter().map(|(p, _)| p).find(|d| fs::read_dir(d).is_ok())
}

/// Ends everything that runs under our account except us. A command has no
/// business after its end, however it managed to stay.
pub fn end_strays() {
    let Ok(us) = account::own() else { return };
    // Never for the account of a person.
    if !us.starts_with("S-1-5-80-") {
        return;
    }
    let mut ids = vec![0u32; 8192];
    let mut bytes = 0;
    // SAFETY: the size matches the buffer, and every handle is checked and closed.
    unsafe {
        if EnumProcesses(ids.as_mut_ptr(), (ids.len() * 4) as u32, &mut bytes) == 0 {
            return;
        }
        for id in ids.into_iter().take(bytes as usize / 4).filter(|id| *id != std::process::id()) {
            if account::of_process(id).is_ok_and(|a| a == us) {
                let p = OpenProcess(PROCESS_TERMINATE, 0, id);
                if !p.is_null() {
                    println!("ending process {id}, which a command has left here");
                    TerminateProcess(p, 1);
                    CloseHandle(p);
                }
            }
        }
    }
}

/// A variable of the PC itself, which only administrators can change.
fn machine_variable(name: &str) -> Option<OsString> {
    machine_text("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment", name)
}

fn machine_text(key: &str, name: &str) -> Option<OsString> {
    let mut buf = vec![0u16; 32_768];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: the size matches the buffer, and the texts end with a zero.
    let code = unsafe {
        let kinds = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
        RegGetValueW(HKEY_LOCAL_MACHINE, wide(key).as_ptr(), wide(name).as_ptr(), kinds, null_mut(), buf.as_mut_ptr().cast(), &mut size)
    };
    let len = buf.iter().position(|c| *c == 0)?;
    (code == 0).then(|| OsString::from_wide(&buf[..len]))
}

/// Lets Node find out full paths by itself. Windows does not tell them to a
/// process that may not pass through closed folders, see [`drop_privileges`].
/// Programs that are not written for Node, such as Turbopack, need the right to pass
/// through folders, see `lock.rs`.
pub fn help_node(own: &Path) -> Result<()> {
    let script = own.join("real-paths.cjs");
    fs::write(&script, include_str!("../../../scripts/real-paths.cjs"))?;
    // In quotes, a backslash would only mark the next character.
    env::set_var("NODE_OPTIONS", format!("--require=\"{}\"", script.display().to_string().replace('\\', "/")));
    Ok(())
}

/// Replaces all variables of this process. Commands may change those of their
/// account, and with a wrong one we could next time start a wrong program.
/// `own` is the folder that commands see as their home.
pub fn clean_environment(own: &Path) -> Result<()> {
    let windows = paths::windows().context("where is Windows?")?;
    let name = env::var_os("COMPUTERNAME");
    for (k, _) in env::vars_os() {
        env::remove_var(k);
    }
    let drive = windows.to_string_lossy().chars().take(2).collect::<String>();
    env::set_var("SystemDrive", &drive);
    env::set_var("SystemRoot", &windows);
    env::set_var("windir", &windows);
    if let Some(n) = name {
        env::set_var("COMPUTERNAME", n);
    }
    if let Some(p) = paths::program_data() {
        env::set_var("ProgramData", &p);
        env::set_var("ALLUSERSPROFILE", &p);
    }
    if let Some(p) = paths::program_files() {
        let x86 = format!("{} (x86)", p.display());
        env::set_var("CommonProgramFiles", p.join("Common Files"));
        env::set_var("CommonProgramFiles(x86)", Path::new(&x86).join("Common Files"));
        env::set_var("ProgramFiles(x86)", x86);
        env::set_var("ProgramW6432", &p);
        env::set_var("ProgramFiles", p);
    }
    // These refer to those above.
    for name in ["ComSpec", "Path", "PATHEXT", "OS", "PSModulePath", "DriverData", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "PROCESSOR_IDENTIFIER", "PROCESSOR_LEVEL", "PROCESSOR_REVISION"] {
        if let Some(v) = machine_variable(name) {
            env::set_var(name, v);
        }
    }
    let (roaming, local) = (own.join("AppData").join("Roaming"), own.join("AppData").join("Local"));
    let temp = local.join("Temp");
    fs::create_dir_all(&roaming)?;
    fs::create_dir_all(&temp)?;
    env::set_var("USERPROFILE", own);
    env::set_var("HOME", own);
    env::set_var("HOMEDRIVE", &drive);
    env::set_var("HOMEPATH", own.to_string_lossy().trim_start_matches(drive.as_str()));
    env::set_var("APPDATA", roaming);
    env::set_var("LOCALAPPDATA", local);
    env::set_var("TEMP", &temp);
    env::set_var("TMP", temp);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_closed_to_everyone_who_is_not_named() {
        let d = tempfile::tempdir().unwrap();
        let (dir, file) = (d.path().join("x"), d.path().join("x/a.txt"));
        fs::create_dir(&dir).unwrap();
        fs::write(&file, "1").unwrap();
        let me = account::own().unwrap();
        // Reading only, also for the owner and for files that were there before.
        set_permissions(&dir, &format!("D:(A;OICI;FRFX;;;{me})(A;;WD;;;{me})")).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "1");
        assert!(fs::write(&file, "2").is_err() && fs::write(dir.join("new"), "").is_err());
        set_permissions(&dir, &format!("D:(A;OICI;FA;;;{me})")).unwrap();
        fs::write(&file, "2").unwrap();
        assert!(set_permissions(&dir, "D:(nonsense").is_err());
        assert!(set_permissions(&dir, "").is_err());
    }

    /// Our account as Windows writes it in permissions. It has a short name for
    /// the first administrator, and never one for a service.
    fn me() -> String {
        let me = account::own().unwrap();
        if me.starts_with("S-1-5-21-") && me.ends_with("-500") { "LA".into() } else { me }
    }

    #[test]
    fn one_account_is_kept_out_and_let_in_again() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("a.txt"), "1").unwrap();
        // Someone else's denial changes nothing for us.
        let (me, other) = (me(), "S-1-5-80-1-2-3-4-5");
        let before = permissions(d.path()).unwrap();
        keep_out(d.path(), other).unwrap();
        assert!(fs::read_dir(d.path()).is_ok());
        keep_out(d.path(), &me).unwrap();
        keep_out(d.path(), &me).unwrap();
        assert!(fs::read_dir(d.path()).is_err());
        let_in(d.path(), &me).unwrap();
        assert!(fs::read_dir(d.path()).is_ok());
        let_in(d.path(), other).unwrap();
        assert_eq!(permissions(d.path()).unwrap(), before);
    }

    #[test]
    fn a_new_folder_is_closed_and_not_from_an_administrator() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x");
        let me = me();
        create_closed(&p, &format!("D:P(A;OICI;FA;;;{me})")).unwrap();
        assert_eq!(permissions(&p).unwrap(), format!("D:P(A;OICI;FA;;;{me})"));
        assert!(create_closed(&p, "D:P(A;;FA;;;SY)").is_err(), "it exists");
        assert!(made_by_administrator(&paths::windows().unwrap().join("System32")).is_ok());
        // Tests may themselves run as an administrator.
        assert_eq!(made_by_administrator(&p).unwrap(), describe(&p, OWNER_SECURITY_INFORMATION).unwrap() == "O:BA");
    }

    #[test]
    fn taking_over_does_not_follow_links() {
        let d = tempfile::tempdir().unwrap();
        let (dir, other) = (d.path().join("dir"), d.path().join("other"));
        fs::create_dir_all(dir.join("locked")).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(dir.join("locked/a.txt"), "1").unwrap();
        fs::write(other.join("mine.txt"), "1").unwrap();
        let made = usync_core::job::command("cmd.exe").args(["/d", "/c", "mklink", "/J"]).arg(dir.join("link")).arg(&other).output().unwrap();
        assert!(made.status.success());
        let before = permissions(&other).unwrap();
        // Only administrators may do that, and tests may run without their rights.
        let me = account::own().unwrap();
        set_permissions(&dir.join("locked"), &format!("D:P(A;;WDWO;;;{me})")).unwrap();
        take_over(&dir).unwrap();
        assert_eq!(permissions(&other).unwrap(), before);
        assert!(other.join("mine.txt").exists());
        let _ = set_permissions(&dir.join("locked"), &format!("D:(A;OICI;FA;;;{me})"));
        let _ = set_permissions(&dir, &format!("D:(A;OICI;FA;;;{me})"));
    }

    #[test]
    fn a_service_without_a_profile_has_nothing_to_remove() {
        assert!(remove_profile("S-1-5-80-1-2-3-4-5").unwrap());
        assert!(holders("S-1-5-80-1-2-3-4-5").is_empty());
    }

    #[test]
    fn people_keep_their_files_there() {
        let p = private();
        let users = paths::profile().unwrap().parent().unwrap().to_path_buf();
        assert!(p.contains(&users), "{p:?}");
        assert!(!p.contains(&paths::windows().unwrap()) && !p.contains(&paths::program_data().unwrap()));
    }

    #[test]
    fn variables_of_the_account_do_not_matter() {
        // In a process of its own, because all tests share their variables.
        if env::var_os("USYNC_TEST_ENVIRONMENT").is_none() {
            let me = "limits::tests::variables_of_the_account_do_not_matter";
            let out = std::process::Command::new(env::current_exe().unwrap())
                .args([me, "--exact", "--nocapture"])
                .envs([("USYNC_TEST_ENVIRONMENT", "1"), ("USYNC_CLAUDE", "C:\\evil.exe"), ("ComSpec", "C:\\evil.exe"), ("SystemRoot", "C:\\evil")])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
            return;
        }
        let d = tempfile::tempdir().unwrap();
        clean_environment(d.path()).unwrap();
        assert!(env::vars_os().all(|(_, v)| !v.to_string_lossy().contains("evil")));
        assert!(env::var_os("USYNC_CLAUDE").is_none());
        for (name, end) in [("ComSpec", "\\system32\\cmd.exe"), ("USERPROFILE", ""), ("PATH", "")] {
            assert!(env::var(name).unwrap().to_lowercase().ends_with(end), "{name}");
        }
        let out = usync_core::job::command("cmd.exe").args(["/d", "/c", "echo %TEMP%"]).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).trim().starts_with(&*d.path().to_string_lossy()));
    }
}

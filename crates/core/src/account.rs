//! Accounts of Windows, written as `S-1-5-…`.
use anyhow::{ensure, Result};
use std::{io::Error, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree, HANDLE},
    Security::{Authorization::ConvertSidToStringSidW, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER},
    System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
};

/// Whose token this is.
///
/// # Safety
/// The token must be open for `TOKEN_QUERY`.
pub unsafe fn of_token(token: HANDLE) -> Result<String> {
    // SAFETY: the buffer is large enough, and Windows ends the text with a zero.
    unsafe {
        let mut buf = vec![0u64; 64];
        let mut size = (buf.len() * 8) as u32;
        let mut text = null_mut();
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), size, &mut size) != 0
            && ConvertSidToStringSidW((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text) != 0;
        ensure!(ok, "reading the account: {}", Error::last_os_error());
        let len = (0..).take_while(|i| *text.add(*i) != 0).count();
        let account = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(account)
    }
}

/// Whose process this is.
///
/// # Safety
/// The handle must be valid.
unsafe fn of_handle(process: HANDLE) -> Result<String> {
    // SAFETY: the token is checked and closed.
    unsafe {
        let mut token = null_mut();
        ensure!(OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0, "opening the token: {}", Error::last_os_error());
        let account = of_token(token);
        CloseHandle(token);
        account
    }
}

/// The account of this process.
pub fn own() -> Result<String> {
    // SAFETY: the pseudo handle of this process is always valid.
    unsafe { of_handle(GetCurrentProcess()) }
}

/// The account of another process, if we may ask.
pub fn of_process(id: u32) -> Result<String> {
    // SAFETY: the handle is checked and closed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        ensure!(!process.is_null(), "opening process {id}: {}", Error::last_os_error());
        let account = of_handle(process);
        CloseHandle(process);
        account
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_has_an_account() {
        let me = own().unwrap();
        assert!(me.starts_with("S-1-5-"), "{me}");
        assert_eq!(of_process(std::process::id()).unwrap(), me);
        assert!(of_process(3).is_err(), "numbers of processes are divisible by four");
    }
}

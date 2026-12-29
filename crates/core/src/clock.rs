//! Local time, for names of files that people read.
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::{SystemInformation::GetLocalTime, Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime}},
};

fn text(t: &SYSTEMTIME) -> String {
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// For example `2026-12-25 14-05-03`: sorts by time and is a valid file name.
pub fn local() -> String {
    // SAFETY: only fills in the structure.
    text(&unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    })
}

/// The same for another moment.
pub fn local_of(t: SystemTime) -> String {
    // Windows counts 100 ns steps since 1601.
    let steps = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
    let file = FILETIME { dwLowDateTime: steps as u32, dwHighDateTime: (steps >> 32) as u32 };
    // SAFETY: only converts between structures on our stack.
    text(&unsafe {
        let (mut utc, mut local) = (std::mem::zeroed(), std::mem::zeroed());
        FileTimeToSystemTime(&file, &mut utc);
        SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local);
        local
    })
}

/// Milliseconds since 1970.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ways_to_get_the_time_agree() {
        // One of them is up to 16 ms behind, so at the end of a second they differ.
        let agree = || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            local() == local_of(SystemTime::now())
        };
        assert!((0..5).any(|_| agree()), "{} {}", local(), local_of(SystemTime::now()));
    }
}

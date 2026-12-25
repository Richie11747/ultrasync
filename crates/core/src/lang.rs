//! Slovak texts for what people see. The command line is in English.
use std::sync::LazyLock;
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

static SLOVAK: LazyLock<bool> = LazyLock::new(|| match std::env::var("USYNC_LANG") {
    Ok(l) => l == "sk",
    Err(_) => {
        // SAFETY: no arguments, cannot fail.
        let primary = unsafe { GetUserDefaultUILanguage() } & 0x3ff;
        const CZECH: u16 = 0x05;
        const SLOVAK: u16 = 0x1b;
        primary == SLOVAK || primary == CZECH
    }
});

pub fn t(english: &'static str, slovak: &'static str) -> &'static str {
    if *SLOVAK {
        slovak
    } else {
        english
    }
}

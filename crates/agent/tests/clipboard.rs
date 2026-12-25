//! Uses the clipboard of a separate, invisible window station, so that the one
//! of the user stays untouched.
use usync_agent::clipboard::{read, write, Clip};
use usync_core::protocol::ClipKind;
use windows_sys::Win32::System::StationsAndDesktops::{CreateWindowStationW, SetProcessWindowStation};

#[test]
fn text_and_pictures_survive_the_clipboard() {
    // SAFETY: plain Win32 calls; the station lives as long as this process.
    unsafe {
        const ALL_ACCESS: u32 = 0x37f;
        let station = CreateWindowStationW(std::ptr::null(), 0, ALL_ACCESS, std::ptr::null());
        assert!(!station.is_null(), "{}", std::io::Error::last_os_error());
        assert_ne!(SetProcessWindowStation(station), 0);
    }
    // Windows may reuse the station of an earlier run, so it need not be empty.
    let text = Clip { kind: ClipKind::Text, data: "Žltý kôň 🐎\r\n2".into() };
    if let Err(e) = write(&text) {
        // Nobody gets a clipboard on a locked PC, not even this separate one.
        assert!(format!("{e:#}").contains("os error 5"), "{e:#}");
        println!("SKIPPED: this PC is locked");
        return;
    }
    assert_eq!(read().unwrap(), Some(text));

    let mut dib = vec![0u8; 40 + 4 * 6];
    dib[0] = 40; // header size
    dib[4] = 3; // width
    dib[8] = 2; // height
    dib[12] = 1; // planes
    dib[14] = 32; // bits
    dib[40..].fill(0x7f);
    let picture = Clip { kind: ClipKind::Image, data: lz4_flex::compress_prepend_size(&dib) };
    write(&picture).unwrap();
    let got = read().unwrap().unwrap();
    assert_eq!(got.kind, ClipKind::Image);
    assert_eq!(lz4_flex::decompress_size_prepended(&got.data).unwrap()[..dib.len()], dib);

    let bomb = Clip { kind: ClipKind::Image, data: vec![0xff; 8] };
    assert!(write(&bomb).is_err());
}

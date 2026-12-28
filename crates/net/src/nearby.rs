//! Looks for a PC by the hardware address of its network card. A card answers for
//! it even when UltraSync is closed there or the firewall lets nobody in, so this
//! tells a PC that is off from one where only UltraSync is missing. Anyone at home
//! could answer with a false address, so it is only a hint, as in [`crate::discovery`].
use serde::Serialize;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::{
    NetworkManagement::IpHelper::{FreeMibTable, GetBestInterface, GetIpNetTable2, ResolveIpNetEntry2, MIB_IPNET_ROW2},
    Networking::WinSock::AF_INET,
};

type Mac = [u8; 6];

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// Its network card answers at this address.
    Here(Ipv4Addr),
    /// Nothing in this network has its network card.
    Gone,
}

/// Looks at the address where the PC was last, and with `everywhere` also at the
/// 254 addresses around it. `None` if this PC is not in that network now, so that it
/// never searches the network of somebody else. Blocks for up to about 6 seconds.
pub fn find(macs: &[Mac], last: &str, everywhere: bool) -> Option<Place> {
    let IpAddr::V4(last) = last.parse::<SocketAddr>().ok()?.ip() else { return None };
    if macs.is_empty() || !last.is_private() || !beside(last) {
        return None;
    }
    if ask(last).is_some_and(|m| macs.contains(&m)) {
        return Some(Place::Here(last));
    }
    if !everywhere {
        return Some(Place::Gone);
    }
    // To send anything to an address, Windows first has to ask who has it.
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    let [a, b, c, _] = last.octets();
    for d in 1..=254 {
        let _ = s.send_to(&[0], (Ipv4Addr::new(a, b, c, d), 9));
    }
    std::thread::sleep(Duration::from_millis(1500));
    // Windows also remembers PCs that are gone, so the one that was found is asked again.
    let found = known().into_iter().find(|(ip, mac)| ip.octets()[..3] == [a, b, c] && macs.contains(mac) && ask(*ip) == Some(*mac));
    Some(found.map_or(Place::Gone, |(ip, _)| Place::Here(ip)))
}

/// Whether this PC would reach `ip` from an address that differs only in the last number.
fn beside(ip: Ipv4Addr) -> bool {
    // Nothing is sent: this only lets Windows choose the network card.
    let from = UdpSocket::bind("0.0.0.0:0").and_then(|s| {
        s.connect((ip, 9))?;
        s.local_addr()
    });
    matches!(from, Ok(SocketAddr::V4(me)) if me.ip().octets()[..3] == ip.octets()[..3])
}

/// Asks the network who has this address now, whatever Windows remembers.
fn ask(ip: Ipv4Addr) -> Option<Mac> {
    let address = u32::from_ne_bytes(ip.octets());
    let mut row = MIB_IPNET_ROW2::default();
    // SAFETY: the row is complete, and no address of our own is given.
    unsafe {
        if GetBestInterface(address, &mut row.InterfaceIndex) != 0 {
            return None;
        }
        row.Address.Ipv4.sin_family = AF_INET;
        row.Address.Ipv4.sin_addr.S_un.S_addr = address;
        (ResolveIpNetEntry2(&mut row, null()) == 0).then(|| mac(&row)).flatten()
    }
}

/// All addresses in the memory of Windows.
fn known() -> Vec<(Ipv4Addr, Mac)> {
    let mut table = null_mut();
    // SAFETY: Windows fills the table with the given number of rows, and it is freed once.
    unsafe {
        if GetIpNetTable2(AF_INET, &mut table) != 0 {
            return vec![];
        }
        let rows = std::slice::from_raw_parts((&raw const (*table).Table).cast::<MIB_IPNET_ROW2>(), (*table).NumEntries as usize);
        let all = rows.iter().filter_map(|r| Some((Ipv4Addr::from(r.Address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()), mac(r)?))).collect();
        FreeMibTable(table.cast());
        all
    }
}

fn mac(row: &MIB_IPNET_ROW2) -> Option<Mac> {
    let mac = row.PhysicalAddress[..6].try_into().ok()?;
    (row.PhysicalAddressLength == 6 && mac != [0; 6]).then_some(mac)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOBODY: Mac = [2, 0, 0, 0, 0, 1];

    #[test]
    fn does_not_search_other_networks() {
        assert_eq!(find(&[NOBODY], "127.0.0.1:47800", true), None);
        assert_eq!(find(&[NOBODY], "8.8.8.8:47800", true), None);
        assert_eq!(find(&[], "192.168.0.1:47800", true), None);
        assert_eq!(find(&[NOBODY], "[::1]:47800", true), None);
    }

    /// Needs a home network: `USYNC_NEAR=192.168.0.1 cargo test -p usync-net -- --ignored nearby`
    #[test]
    #[ignore]
    fn finds_a_device_that_moved() {
        let ip: Ipv4Addr = std::env::var("USYNC_NEAR").unwrap().parse().unwrap();
        let mac = ask(ip).expect("nobody has this address");
        let [a, b, c, _] = ip.octets();
        assert_eq!(find(&[mac], &format!("{ip}:1"), false), Some(Place::Here(ip)));
        // An address that nobody has, as after a move.
        let free = (2..=254).rev().map(|d| Ipv4Addr::new(a, b, c, d)).find(|i| beside(*i) && ask(*i).is_none()).unwrap();
        assert_eq!(find(&[mac], &format!("{free}:1"), false), Some(Place::Gone));
        assert_eq!(find(&[mac], &format!("{free}:1"), true), Some(Place::Here(ip)));
        assert_eq!(find(&[NOBODY], &format!("{ip}:1"), true), Some(Place::Gone));
    }
}

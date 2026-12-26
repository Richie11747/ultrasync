use serde::{Deserialize, Serialize};
use std::ptr::null_mut;
use sysinfo::System;
use windows_sys::Win32::{
    NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GAA_FLAG_SKIP_UNICAST,
        IP_ADAPTER_ADDRESSES_LH,
    },
    System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SystemInfo {
    pub cpu: String,
    pub threads: usize,
    pub ram_total: u64,
    pub ram_available: u64,
    /// Share of all CPU threads in use right now, 0 to 100.
    pub cpu_load: f32,
}

impl SystemInfo {
    /// Takes about 200 ms, because load is measured over an interval.
    pub fn collect() -> Self {
        let mut s = System::new();
        s.refresh_memory();
        s.refresh_cpu_all();
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        s.refresh_cpu_usage();
        read(&s)
    }
}

fn read(s: &System) -> SystemInfo {
    SystemInfo {
        cpu: s.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
        threads: s.cpus().len(),
        ram_total: s.total_memory(),
        ram_available: s.available_memory(),
        cpu_load: s.global_cpu_usage(),
    }
}

/// Repeated measurements without waiting, for a live display.
pub struct Monitor(System);

impl Default for Monitor {
    fn default() -> Self {
        let mut s = System::new();
        s.refresh_cpu_all();
        Self(s)
    }
}

impl Monitor {
    /// The load is an average since the last call.
    pub fn sample(&mut self) -> SystemInfo {
        self.0.refresh_memory();
        self.0.refresh_cpu_usage();
        read(&self.0)
    }
}

/// Hardware addresses of the network cards and Wi-Fi adapters.
pub fn macs() -> Vec<[u8; 6]> {
    const ETHERNET: u32 = 6;
    const WIFI: u32 = 71;
    let flags = GAA_FLAG_SKIP_UNICAST | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 64 * 1024u32;
    // u64 gives the alignment that the structures need.
    let mut buf = vec![0u64; size as usize / 8];
    let mut found = vec![];
    // SAFETY: the buffer has the given size, and Windows links the entries in it.
    unsafe {
        if GetAdaptersAddresses(0, flags, null_mut(), buf.as_mut_ptr().cast(), &mut size) != 0 {
            return found;
        }
        let mut a = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !a.is_null() {
            let x = &*a;
            // The second lowest bit marks addresses made up by software.
            if matches!(x.IfType, ETHERNET | WIFI) && x.PhysicalAddressLength == 6 && x.PhysicalAddress[0] & 2 == 0 {
                found.push(x.PhysicalAddress[..6].try_into().expect("six bytes"));
            }
            a = x.Next;
        }
    }
    found.truncate(8);
    found
}

/// Whether this PC runs on its battery now.
pub fn on_battery() -> bool {
    // SAFETY: zeros are valid for this structure, which Windows fills.
    unsafe {
        let mut s: SYSTEM_POWER_STATUS = std::mem::zeroed();
        GetSystemPowerStatus(&mut s) != 0 && s.ACLineStatus == 0
    }
}

/// Memory of this PC in bytes.
pub fn ram_total() -> u64 {
    static TOTAL: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| {
        let mut s = System::new();
        s.refresh_memory();
        s.total_memory()
    });
    *TOTAL
}

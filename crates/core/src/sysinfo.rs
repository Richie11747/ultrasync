use serde::{Deserialize, Serialize};
use std::ptr::null_mut;
use sysinfo::System;
use windows_sys::Win32::{
    Foundation::FILETIME,
    NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GAA_FLAG_SKIP_UNICAST,
        IP_ADAPTER_ADDRESSES_LH,
    },
    System::{
        Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
        Threading::GetSystemTimes,
    },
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
        let mut m = Monitor::default();
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        m.sample()
    }
}

/// How long all threads of the processor have been idle, and how long they have
/// existed. The counters of performance, which sysinfo uses, are closed to the
/// services of a silent PC and would say 0 %.
fn times() -> (u64, u64) {
    let number = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
    // SAFETY: zeros are valid for these structures, which Windows fills.
    unsafe {
        let [mut idle, mut kernel, mut user]: [FILETIME; 3] = std::mem::zeroed();
        GetSystemTimes(&mut idle, &mut kernel, &mut user);
        // The kernel includes the idle time.
        (number(idle), number(kernel) + number(user))
    }
}

/// Repeated measurements without waiting, for a live display.
pub struct Monitor {
    system: System,
    before: (u64, u64),
    load: f32,
}

impl Default for Monitor {
    fn default() -> Self {
        let mut system = System::new();
        // Its name and number of threads.
        system.refresh_cpu_all();
        Self { system, before: times(), load: 0.0 }
    }
}

impl Monitor {
    /// The load is an average since the last call.
    pub fn sample(&mut self) -> SystemInfo {
        let s = &mut self.system;
        s.refresh_memory();
        let now = times();
        let (idle, all) = (now.0.saturating_sub(self.before.0), now.1.saturating_sub(self.before.1));
        // Windows counts in steps of about 16 ms.
        if all > 0 {
            self.load = (100.0 * (1.0 - idle as f32 / all as f32)).clamp(0.0, 100.0);
            self.before = now;
        }
        SystemInfo {
            cpu: s.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
            threads: s.cpus().len(),
            ram_total: s.total_memory(),
            ram_available: s.available_memory(),
            cpu_load: self.load,
        }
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

/// Memory in bytes that programs could still get now.
pub fn ram_available() -> u64 {
    let mut s = System::new();
    s.refresh_memory();
    s.available_memory()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_busy_processor_is_seen() {
        let mut m = Monitor::default();
        let n = m.sample().threads;
        assert!(n > 0);
        let end = Instant::now() + Duration::from_secs(1);
        std::thread::scope(|s| {
            for _ in 0..n {
                s.spawn(|| while Instant::now() < end {});
            }
        });
        let load = m.sample().cpu_load;
        assert!(load > 60.0, "{load}");
    }
}

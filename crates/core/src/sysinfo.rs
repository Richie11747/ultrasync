use serde::{Deserialize, Serialize};
use sysinfo::System;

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
        Self {
            cpu: s.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
            threads: s.cpus().len(),
            ram_total: s.total_memory(),
            ram_available: s.available_memory(),
            cpu_load: s.global_cpu_usage(),
        }
    }
}

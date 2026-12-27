//! Total CPU and memory use, straight from Windows.
use windows::Win32::{
    Foundation::FILETIME,
    System::{SystemInformation::*, Threading::GetSystemTimes},
};

#[derive(Default)]
pub struct Stats {
    last: (u64, u64),
    pub cpu: u32,
    pub ram: u32,
    pub used_gb: f32,
    pub total_gb: f32,
}

impl Stats {
    /// Take a new reading. Returns true if a shown number changed.
    pub fn update(&mut self) -> bool {
        let before = (self.cpu, self.ram);
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe {
            if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() {
                let n = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
                let now = (n(idle), n(kernel) + n(user)); // kernel time includes idle
                let (idle, all) = (now.0.saturating_sub(self.last.0), now.1.saturating_sub(self.last.1));
                if self.last.1 != 0 && all > 0 {
                    self.cpu = (100 - (idle * 100 / all).min(100)) as u32;
                }
                self.last = now;
            }
            if GlobalMemoryStatusEx(&mut m).is_ok() {
                let gb = |b: u64| b as f32 / (1u64 << 30) as f32;
                self.ram = m.dwMemoryLoad;
                self.total_gb = gb(m.ullTotalPhys);
                self.used_gb = gb(m.ullTotalPhys - m.ullAvailPhys);
            }
        }
        before != (self.cpu, self.ram)
    }
}

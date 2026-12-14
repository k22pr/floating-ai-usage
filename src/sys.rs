//! Whole-PC CPU and memory (spec 5.3 "PC 사용량").
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

#[derive(Clone, Copy, Default, Debug)]
pub struct CpuTimes { pub idle: u64, pub kernel: u64, pub user: u64 }

pub fn cpu_times() -> CpuTimes {
    let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { let _ = GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)); }
    let q = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    CpuTimes { idle: q(i), kernel: q(k), user: q(u) }
}

/// (used, total) bytes.
pub fn memory() -> (u64, u64) {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { let _ = GlobalMemoryStatusEx(&mut m); }
    (m.ullTotalPhys.saturating_sub(m.ullAvailPhys), m.ullTotalPhys)
}

/// Busy share between two samples; kernel time includes idle.
pub fn cpu_pct(prev: CpuTimes, cur: CpuTimes) -> f32 {
    let total = cur.kernel.saturating_sub(prev.kernel) + cur.user.saturating_sub(prev.user);
    let idle = cur.idle.saturating_sub(prev.idle);
    if total == 0 { 0.0 } else { (100.0 * (1.0 - idle as f64 / total as f64)).clamp(0.0, 100.0) as f32 }
}

/// "9.8/32G": one decimal under 10 GB, whole numbers above.
pub fn fmt_mem(used: u64, total: u64) -> String {
    let g = |b: u64| {
        let v = b as f64 / (1u64 << 30) as f64;
        if v >= 10.0 { format!("{v:.0}") } else { format!("{v:.1}") }
    };
    format!("{}/{}G", g(used), g(total))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn cpu_pct_from_deltas() {
        let a = CpuTimes { idle: 100, kernel: 200, user: 100 };
        assert_eq!(cpu_pct(a, CpuTimes { idle: 175, kernel: 300, user: 200 }), 62.5); // idle 75 / 전체 200
        assert_eq!(cpu_pct(a, a), 0.0);
    }
    #[test] fn fmt_mem_forms() { const G: u64 = 1 << 30; assert_eq!(fmt_mem(98 * G / 10, 32 * G), "9.8/32G"); assert_eq!(fmt_mem(12 * G, 64 * G), "12/64G"); }
}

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
/// The CPU's model from the registry, shortened by `short_cpu` ("i9-14900KS"); empty if unreadable.
pub fn cpu_name() -> String {
    use windows::Win32::System::Registry::*;
    use windows::core::w;
    let (key, val) = (w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"), w!("ProcessorNameString"));
    let mut buf = [0u16; 128];
    let mut len = (buf.len() * 2) as u32;
    let ok = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, val, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) }.is_ok();
    if !ok { return String::new(); }
    short_cpu(&String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]))
}

/// Model number only, so it fits the row's right column: the last word with a digit, ignoring "@ 3.20GHz" and "16-Core".
pub fn short_cpu(full: &str) -> String {
    let full = full.split('@').next().unwrap_or("").trim();
    let model = full.split_whitespace().filter(|t| !t.to_ascii_lowercase().ends_with("-core")).rfind(|t| t.chars().any(|c| c.is_ascii_digit()));
    model.unwrap_or(full).chars().filter(|c| !c.is_control()).take(12).collect()
}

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
    #[test] fn cpu_model_short() {
        assert_eq!(short_cpu("Intel(R) Core(TM) i9-14900KS"), "i9-14900KS");
        assert_eq!(short_cpu("Intel(R) Core(TM) i7-8700 CPU @ 3.20GHz"), "i7-8700");
        assert_eq!(short_cpu("AMD Ryzen 9 7950X 16-Core Processor"), "7950X");
        assert_eq!(short_cpu("Intel(R) Core(TM) Ultra 7 155H"), "155H");
        assert_eq!(short_cpu("Snapdragon(R) X Elite - X1E80100 - Qualcomm(R) Oryon(TM) CPU"), "X1E80100");
        assert_eq!(short_cpu("Weird Chip"), "Weird Chip"); // no model number: keep, clipped
        assert_eq!(short_cpu("  "), "");
    }
}

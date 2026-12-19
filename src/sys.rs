//! Whole-PC CPU, memory, GPU and network (spec 5.3 "PC 사용량").
use std::time::Instant;
use windows::Wdk::Graphics::Direct3D::*;
use windows::Win32::Foundation::{FILETIME, LUID};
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

/// The GPU with the most dedicated memory (the discrete one on a laptop), sampled like Task Manager:
/// the busiest engine's share of the time since the last sample. Kernel counters, no driver loaded.
pub struct Gpu { luid: LUID, nodes: u32, segs: u32, vram: u64, prev: Vec<i64>, at: Instant, pub name: String }

impl Gpu {
    pub fn find() -> Option<Gpu> {
        use windows::Win32::Graphics::Dxgi::*;
        let f: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let best = (0..).map_while(|i| unsafe { f.EnumAdapters1(i) }.ok()).filter_map(|a| unsafe { a.GetDesc1() }.ok())
            .filter(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
            .max_by_key(|d| d.DedicatedVideoMemory)?;
        let q = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_ADAPTER, AdapterLuid: best.AdapterLuid, ..Default::default() };
        let (nodes, segs) = unsafe { D3DKMTQueryStatistics(&q).is_ok().then_some((q.QueryResult.AdapterInformation.NodeCount, q.QueryResult.AdapterInformation.NbSegments))? };
        let name = String::from_utf16_lossy(&best.Description[..best.Description.iter().position(|&c| c == 0).unwrap_or(0)]);
        let mut g = Gpu { luid: best.AdapterLuid, nodes, segs, vram: best.DedicatedVideoMemory as u64, prev: Vec::new(), at: Instant::now(), name: short_gpu(&name) };
        g.prev = g.times()?;
        Some(g)
    }

    /// Busiest engine %, since the previous call. None if the counters can't be read.
    pub fn sample(&mut self) -> Option<f32> {
        let cur = self.times()?;
        let dt = self.at.elapsed().as_nanos() as i64 / 100;
        let pct = gpu_pct(&self.prev, &cur, dt);
        (self.prev, self.at) = (cur, Instant::now());
        Some(pct)
    }

    /// Dedicated video memory (used, total) bytes, as Task Manager counts it: resident bytes of the
    /// on-card segments (aperture segments are shared system memory). None on an integrated GPU (no own memory).
    pub fn vram(&self) -> Option<(u64, u64)> {
        let used = (0..self.segs).filter_map(|s| unsafe {
            let mut q = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_SEGMENT, AdapterLuid: self.luid, ..Default::default() };
            q.Anonymous.QuerySegment.SegmentId = s;
            let i = D3DKMTQueryStatistics(&q).is_ok().then_some(q.QueryResult.SegmentInformation)?;
            (i.Aperture == 0).then_some(i.BytesResident)
        }).sum();
        (self.vram >= 256 << 20).then_some((used, self.vram))
    }

    /// Each engine's total running time, in 100 ns.
    fn times(&self) -> Option<Vec<i64>> {
        (0..self.nodes).map(|n| unsafe {
            let mut q = D3DKMT_QUERYSTATISTICS { Type: D3DKMT_QUERYSTATISTICS_NODE, AdapterLuid: self.luid, ..Default::default() };
            q.Anonymous.QueryNode.NodeId = n;
            D3DKMTQueryStatistics(&q).is_ok().then_some(q.QueryResult.NodeInformation.GlobalInformation.RunningTime)
        }).collect()
    }
}

/// Busiest engine's share of `dt` (100 ns units), 0–100.
pub fn gpu_pct(prev: &[i64], cur: &[i64], dt: i64) -> f32 {
    if dt <= 0 { return 0.0; }
    prev.iter().zip(cur).map(|(p, c)| (c - p) as f64 * 100.0 / dt as f64).fold(0.0f64, f64::max).clamp(0.0, 100.0) as f32
}

/// Model only, so it fits the row's right column: vendor and brand words dropped ("NVIDIA GeForce RTX 4090" → "RTX 4090").
pub fn short_gpu(full: &str) -> String {
    let drop = ["nvidia", "geforce", "amd", "radeon", "intel", "graphics", "laptop", "gpu"];
    let words: Vec<&str> = full.split_whitespace().map(|w| w.trim_end_matches("(R)").trim_end_matches("(TM)")).map(|w| if w == "SUPER" { "S" } else { w }).collect();
    let kept: Vec<&str> = words.iter().copied().filter(|w| !drop.contains(&w.to_ascii_lowercase().as_str())).collect();
    let s = if kept.is_empty() { words.iter().copied().find(|w| w.eq_ignore_ascii_case("radeon")).unwrap_or(full).to_string() } else { kept.join(" ") };
    s.chars().filter(|c| !c.is_control()).take(11).collect()
}

/// Bytes received and sent so far by the physical adapters that are up (no loopback, virtual or filter rows).
pub fn net_bytes() -> Option<(u64, u64)> {
    use windows::Win32::NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp};
    unsafe {
        let mut t = std::ptr::null_mut();
        GetIfTable2(&mut t).ok().ok()?;
        let rows = std::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize);
        // flags bit 0 = HardwareInterface, bit 1 = FilterInterface (an extra row for the same NIC, would count twice)
        let sum = rows.iter().filter(|r| r.InterfaceAndOperStatusFlags._bitfield & 3 == 1 && r.OperStatus == IfOperStatusUp)
            .fold((0, 0), |(i, o), r| (i + r.InOctets, o + r.OutOctets));
        FreeMibTable(t as _);
        Some(sum)
    }
}

/// Bytes per second down and up between two `net_bytes` readings; a counter that went back (adapter gone) counts as 0.
pub fn net_rate(prev: (u64, u64), cur: (u64, u64), secs: f64) -> (f64, f64) {
    if secs <= 0.0 {
        return (0.0, 0.0);
    }
    (cur.0.saturating_sub(prev.0) as f64 / secs, cur.1.saturating_sub(prev.1) as f64 / secs)
}

/// At most 4 characters, so the column never jumps: "0K"–"999K", "1.0M"–"9.9M", "10M"–"999M", then "1.0G".
pub fn fmt_rate(bps: f64) -> String {
    let k = bps / 1024.0;
    match k {
        _ if k < 999.5 => format!("{k:.0}K"),
        _ if k < 9.95 * 1024.0 => format!("{:.1}M", k / 1024.0),
        _ if k < 999.5 * 1024.0 => format!("{:.0}M", k / 1024.0),
        _ => format!("{:.1}G", k / 1048576.0),
    }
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
    #[test] fn gpu_pct_busiest_engine() {
        // two engines over 1 s (10,000,000 × 100 ns): 3D busy 40%, copy 90% → 90, like Task Manager
        assert_eq!(gpu_pct(&[100, 0], &[4_000_100, 9_000_000], 10_000_000), 90.0);
        assert_eq!(gpu_pct(&[5], &[5], 10_000_000), 0.0);
        assert_eq!(gpu_pct(&[0], &[20_000_000], 10_000_000), 100.0); // clamped
        assert_eq!(gpu_pct(&[0], &[1], 0), 0.0);                      // no time passed
    }
    #[test] fn gpu_model_short() {
        assert_eq!(short_gpu("NVIDIA GeForce RTX 4090"), "RTX 4090");
        assert_eq!(short_gpu("AMD Radeon RX 7900 XTX"), "RX 7900 XTX");
        assert_eq!(short_gpu("Intel(R) Arc(TM) A770 Graphics"), "Arc A770");
        assert_eq!(short_gpu("Intel(R) UHD Graphics 770"), "UHD 770");
        assert_eq!(short_gpu("AMD Radeon(TM) Graphics"), "Radeon");       // nothing but brand words: keep the brand
        assert_eq!(short_gpu("NVIDIA GeForce RTX 4060 Laptop GPU"), "RTX 4060");
        assert_eq!(short_gpu("NVIDIA GeForce RTX 4080 SUPER"), "RTX 4080 S"); // fits the column like "i9-14900KS"
    }
    #[test] fn net_rate_per_second() {
        assert_eq!(net_rate((1000, 500), (3048, 1524), 2.0), (1024.0, 512.0));
        assert_eq!(net_rate((5000, 5000), (100, 100), 2.0), (0.0, 0.0)); // adapter gone: counter went back
        assert_eq!(net_rate((0, 0), (10, 10), 0.0), (0.0, 0.0));
    }
    #[test] fn rate_fits_4_chars() {
        const M: f64 = 1048576.0;
        assert_eq!(fmt_rate(0.0), "0K");
        assert_eq!(fmt_rate(80.0 * 1024.0), "80K");
        assert_eq!(fmt_rate(999.0 * 1024.0), "999K");
        assert_eq!(fmt_rate(1000.0 * 1024.0), "1.0M"); // not "1000K"
        assert_eq!(fmt_rate(1.2 * M), "1.2M");
        assert_eq!(fmt_rate(9.97 * M), "10M");          // not "10.0M"
        assert_eq!(fmt_rate(120.0 * M), "120M");
        assert_eq!(fmt_rate(1.5 * 1024.0 * M), "1.5G");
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

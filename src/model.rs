#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Status { Ok, NotInstalled, NotLoggedIn, TokenExpired, Unexpected, Error }

#[derive(Clone, PartialEq, Debug)]
pub struct UsageWindow {
    pub group: Option<String>,
    pub minutes: u32,
    pub remaining: f32,
    pub resets_at: Option<i64>, // epoch ms, None = not started
}

#[derive(Clone, Debug)]
pub struct ProviderUsage {
    pub id: &'static str,
    pub plan: Option<String>,
    pub windows: Vec<UsageWindow>,
    pub status: Status,
    pub fetched_at: Option<i64>,
}

impl ProviderUsage {
    pub fn new(id: &'static str, status: Status) -> Self {
        ProviderUsage { id, plan: None, windows: Vec::new(), status, fetched_at: None }
    }
}

/// Percent clamped to 0..=100; NaN/inf → None.
pub fn pct(v: f64) -> Option<f32> {
    v.is_finite().then(|| v.clamp(0.0, 100.0) as f32)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// RFC 3339 → epoch ms (`YYYY-MM-DDTHH:MM:SS[.f][Z|±HH:MM]`).
pub fn iso_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse().ok() };
    if b.len() < 20 || b.get(4) != Some(&b'-') || b.get(10) != Some(&b'T') {
        return None;
    }
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let secs = num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)?;
    let mut i = 19;
    let mut ms = 0;
    if b.get(i) == Some(&b'.') {
        let start = i + 1;
        i = start;
        while b.get(i).is_some_and(u8::is_ascii_digit) { i += 1; }
        let frac = s.get(start..i.min(start + 3))?;
        ms = frac.parse::<i64>().ok()? * 10i64.pow(3 - frac.len() as u32);
    }
    let off = match b.get(i)? {
        b'Z' | b'z' => 0,
        c @ (b'+' | b'-') => (num(i + 1..i + 3)? * 3600 + num(i + 4..i + 6)? * 60) * if *c == b'-' { -1 } else { 1 },
        _ => return None,
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // days from civil (Howard Hinnant)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some((days * 86_400 + secs - off) * 1000 + ms)
}

const BIDI: &[char] = &['\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}'];

/// Strip control/bidi characters and cut to 64 chars (spec 5.7).
pub fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && !BIDI.contains(c)).take(64).collect::<String>().trim().to_string()
}

/// `clean` + first letter upper-cased ("max" → "Max").
pub fn cap(s: &str) -> String {
    let s = clean(s);
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// Overwrite secrets before they are freed (volatile so the stores are not optimized away).
pub fn wipe<T: Copy + Default>(b: &mut [T]) {
    for x in b.iter_mut() {
        unsafe { std::ptr::write_volatile(x, T::default()) };
    }
}

/// Reset times outside now ± 400 days are treated as unknown.
pub fn sane_reset(ms: i64, now: i64) -> Option<i64> {
    const SPAN: i64 = 400 * 86_400_000;
    (ms.abs_diff(now) <= SPAN as u64).then_some(ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn iso_ms_forms() {
        assert_eq!(iso_ms("2026-12-14T08:00:00Z"), Some(1_797_235_200_000));
        assert_eq!(iso_ms("2026-12-14T08:00:00.5+00:00"), Some(1_797_235_200_500));
        assert_eq!(iso_ms("2026-12-14T17:00:00+09:00"), Some(1_797_235_200_000));
        assert_eq!(iso_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_ms("not a date"), None);
    }
    #[test] fn pct_rejects_nan() { assert_eq!(pct(f64::NAN), None); assert_eq!(pct(130.0), Some(100.0)); assert_eq!(pct(-3.0), Some(0.0)); }
    #[test] fn cap_strips_controls() { assert_eq!(cap("max\u{202E}\n"), "Max"); assert_eq!(clean(&"가".repeat(100)).chars().count(), 64); }
    #[test] fn sane_reset_window() { let now = 1_797_206_400_000; assert_eq!(sane_reset(now + 1, now), Some(now + 1)); assert_eq!(sane_reset(i64::MAX, now), None); assert_eq!(sane_reset(0, now), None); }
}

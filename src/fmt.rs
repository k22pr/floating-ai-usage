//! Pure display helpers (spec 5.3).
use crate::i18n::{T, t, tf};
use crate::model::{ProviderUsage, Status, UsageWindow};

/// Time until reset in the UI language ("3d 4h", "3일 4시간", "3日4時間") | not started | resetting.
pub fn fmt_reset(resets_at: Option<i64>, now: i64) -> String {
    let Some(r) = resets_at else { return t(T::NotStarted).into() };
    let left = r.saturating_sub(now);
    if left <= 0 {
        return t(T::Resetting).into();
    }
    let m = left / 60_000;
    let (gap, d, h, mi) = (t(T::UnitGap), t(T::Day), t(T::Hour), t(T::Min));
    match (m / 1440, m % 1440 / 60, m % 60) {
        (dd, hh, _) if dd > 0 => format!("{dd}{d}{gap}{hh}{h}"),
        (_, hh, mm) if hh > 0 => format!("{hh}{h}{gap}{mm}{mi}"),
        (_, _, mm) => format!("{mm}{mi}"),
    }
}

/// Bar/number value and pace tick for the chosen mode: % remaining with time ahead, or % used with time elapsed.
pub fn shown(w: &UsageWindow, used: bool, now: i64) -> (f32, Option<f32>) {
    let p = pace(w, now);
    if used { (100.0 - w.remaining, p.map(|p| 1.0 - p)) } else { (w.remaining, p) }
}

/// Pace tick position: share of the window still ahead. None for not-started or past windows.
pub fn pace(w: &UsageWindow, now: i64) -> Option<f32> {
    let left = w.resets_at?.saturating_sub(now);
    (left > 0 && w.minutes > 0).then(|| (left as f64 / (f64::from(w.minutes) * 60_000.0)).min(1.0) as f32)
}

#[derive(PartialEq, Debug, Clone, Copy)]
pub enum Tone { Normal, Warn, Crit }

/// Remaining-% colour: ≤20 warn, ≤5 critical (on the rounded value shown).
pub fn tone(remaining: f32) -> Tone {
    match remaining.round() {
        r if r <= 5.0 => Tone::Crit,
        r if r <= 20.0 => Tone::Warn,
        _ => Tone::Normal,
    }
}

/// PC usage colour: ≥80 warn, ≥95 critical.
pub fn used_tone(used: f32) -> Tone {
    match used.round() {
        u if u >= 95.0 => Tone::Crit,
        u if u >= 80.0 => Tone::Warn,
        _ => Tone::Normal,
    }
}

pub fn label(w: &UsageWindow) -> String {
    let group = w.group.as_deref().map(|g| if g == "Claude and GPT models" { t(T::OtherModels) } else { g });
    match (group, w.minutes) {
        (None, 300) => t(T::Hours5).into(),
        (None, 10080) => t(T::Weekly).into(),
        (None, m) => format!("{}h", m / 60),
        (Some(g), 300) => format!("{g} 5h"),
        (Some(g), 10080) => format!("{g} {}", t(T::Weekly)),
        (Some(g), m) => format!("{g} {}h", m / 60),
    }
}

/// The window the one-line view shows: lowest remaining among started windows.
/// The agent's main pool as (shortest, longest) window — 5h over weekly. Ungrouped windows first (Claude, Codex),
/// else agy's Gemini pool, else the first group; model-scoped extras (Fable, other models) stay in the detail view.
pub fn main_pair(p: &ProviderUsage) -> Vec<&UsageWindow> {
    let pool = if p.windows.iter().any(|w| w.group.is_none()) {
        None
    } else {
        p.windows.iter().find(|w| w.group.as_deref() == Some("Gemini")).or(p.windows.first()).and_then(|w| w.group.as_deref())
    };
    let mut v: Vec<_> = p.windows.iter().filter(|w| w.group.as_deref() == pool).collect();
    v.sort_by_key(|w| w.minutes);
    match v.len() {
        0 | 1 => v,
        n => vec![v[0], v[n - 1]],
    }
}

/// What the line / taskbar view draws: the pair, or with `lowest` only the one with less left.
pub fn line_windows(p: &ProviderUsage, lowest: bool) -> Vec<&UsageWindow> {
    let v = main_pair(p);
    if !lowest { return v; }
    v.into_iter().min_by(|a, b| a.remaining.total_cmp(&b.remaining)).into_iter().collect()
}

pub fn err_text(s: Status, short: bool) -> Option<&'static str> {
    Some(match (s, short) {
        (Status::TokenExpired, false) => t(T::TokenExpiredLong),
        (Status::TokenExpired, true) => t(T::TokenExpired),
        (Status::NotLoggedIn, _) => t(T::LoginNeeded),
        (Status::Unexpected | Status::Error, false) => t(T::ReadFailedLong),
        (Status::Unexpected | Status::Error, true) => t(T::ReadFailed),
        (Status::Ok | Status::NotInstalled, _) => return None,
    })
}

pub fn ago(fetched_at: i64, now: i64) -> String {
    let m = now.saturating_sub(fetched_at).max(0) / 60_000;
    match m {
        0 => t(T::JustNow).into(),
        1..=59 => tf(T::MinAgo, m),
        _ => tf(T::HoursAgo, m / 60),
    }
}

pub fn name(id: &str, short: bool) -> &'static str {
    match (id, short) {
        ("claude", _) => "Claude",
        ("codex", _) => "Codex",
        (_, true) => "AGY",
        _ => "Antigravity",
    }
}

/// cubic-bezier(0.22, 1, 0.36, 1): solve x(s) = t by bisection, return y(s).
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t == 0.0 || t == 1.0 {
        return t;
    }
    let bez = |s: f32, p1: f32, p2: f32| 3.0 * (1.0 - s) * (1.0 - s) * s * p1 + 3.0 * (1.0 - s) * s * s * p2 + s * s * s;
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if bez(mid, 0.22, 0.36) < t { lo = mid } else { hi = mid }
    }
    bez((lo + hi) / 2.0, 1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{T, t, tf};
use crate::model::{ProviderUsage, Status, UsageWindow};
    const H: i64 = 3_600_000; const M: i64 = 60_000; const NOW: i64 = 1_797_206_400_000; // 2026-12-14T00:00Z
    fn win(minutes: u32, remaining: f32, resets_at: Option<i64>) -> UsageWindow { UsageWindow { group: None, minutes, remaining, resets_at } }
    #[test] fn fmt_reset_forms() {
        assert_eq!(fmt_reset(Some(NOW + 76 * H), NOW), "3일 4시간");
        assert_eq!(fmt_reset(Some(NOW + 2 * H + 13 * M), NOW), "2시간 13분");
        assert_eq!(fmt_reset(Some(NOW + 45 * M), NOW), "45분");
        assert_eq!(fmt_reset(None, NOW), "시작 전");
        let at = |l| { crate::i18n::set(l); [fmt_reset(Some(NOW + 76 * H), NOW), fmt_reset(Some(NOW + 2 * H + 13 * M), NOW)] };
        assert_eq!(at(crate::i18n::Lang::En), ["3d 4h", "2h 13m"]);
        assert_eq!(at(crate::i18n::Lang::Ja), ["3日4時間", "2時間13分"]);
        assert_eq!(at(crate::i18n::Lang::Zh), ["3天4小时", "2小时13分"]);
    }
    #[test] fn fmt_reset_past() { assert_eq!(fmt_reset(Some(NOW - 1), NOW), "갱신 중"); }
    #[test] fn extremes_do_not_panic() { let _ = fmt_reset(Some(i64::MAX), i64::MIN); let _ = ago(i64::MIN, i64::MAX); assert_eq!(pace(&win(300, 1.0, Some(i64::MAX)), i64::MIN), Some(1.0)); }
    #[test] fn pace_half() { assert_eq!(pace(&win(300, 50.0, Some(NOW + 150 * M)), NOW), Some(0.5)); assert_eq!(pace(&win(300, 50.0, None), NOW), None); }
    #[test] fn tone_edges() { assert_eq!(tone(21.0), Tone::Normal); assert_eq!(tone(20.0), Tone::Warn); assert_eq!(tone(5.4), Tone::Crit); }
    #[test] fn labels() {
        assert_eq!(label(&win(300, 1.0, None)), "5시간");
        assert_eq!(label(&win(10080, 1.0, None)), "주간");
        assert_eq!(label(&UsageWindow { group: Some("Gemini".into()), ..win(10080, 1.0, None) }), "Gemini 주간");
    }
    #[test] fn main_pair_short_then_long() {
        let g = |n: &str, m, r| UsageWindow { group: Some(n.into()), ..win(m, r, Some(NOW)) };
        let mut p = ProviderUsage::new("claude", Status::Ok);
        p.windows = vec![win(10080, 59.0, Some(NOW)), win(300, 93.0, Some(NOW)), g("Fable", 10080, 100.0)];
        assert_eq!(main_pair(&p).iter().map(|w| (w.minutes, w.remaining)).collect::<Vec<_>>(), [(300, 93.0), (10080, 59.0)]);
        // agy: the Gemini pool, never "Claude and GPT models"
        p.windows = vec![g("Claude and GPT models", 300, 1.0), g("Claude and GPT models", 10080, 2.0), g("Gemini", 300, 88.0), g("Gemini", 10080, 77.0)];
        assert_eq!(main_pair(&p).iter().map(|w| w.remaining).collect::<Vec<_>>(), [88.0, 77.0]);
        p.windows = vec![g("New Pool", 1440, 50.0)];                      // one window → one gauge
        assert_eq!(main_pair(&p).len(), 1);
        p.windows.clear();
        assert!(main_pair(&p).is_empty());
    }
    #[test] fn line_windows_lowest_only() {
        let mut p = ProviderUsage::new("claude", Status::Ok);
        p.windows = vec![win(10080, 59.0, Some(NOW)), win(300, 93.0, Some(NOW))];
        assert_eq!(line_windows(&p, false).len(), 2);
        assert_eq!(line_windows(&p, true).iter().map(|w| w.minutes).collect::<Vec<_>>(), [10080]);
        p.windows.clear();
        assert!(line_windows(&p, true).is_empty());
    }
    #[test] fn err_texts() { assert_eq!(err_text(Status::TokenExpired, true), Some("토큰 만료")); assert_eq!(err_text(Status::Ok, false), None); }
    #[test] fn ease_ends_and_monotonic() {
        assert_eq!(ease(0.0), 0.0); assert!((ease(1.0) - 1.0).abs() < 1e-4); assert_eq!(ease(2.0), ease(1.0));
        assert!((1..=100).all(|i| ease(i as f32 / 100.0) >= ease((i - 1) as f32 / 100.0)));
        assert!(ease(0.5) > 0.8); // 앞에서 빨리 움직이는 곡선
    }
    #[test] fn ago_forms() { assert_eq!(ago(NOW - 30_000, NOW), "방금"); assert_eq!(ago(NOW - 5 * M, NOW), "5분 전"); assert_eq!(ago(NOW - 2 * H, NOW), "2시간 전"); }
    #[test] fn shown_used_or_remaining() {
        let w = win(300, 72.0, Some(NOW + 75 * M)); // 75 of 300 minutes left
        assert_eq!(shown(&w, false, NOW), (72.0, Some(0.25)));
        assert_eq!(shown(&w, true, NOW), (28.0, Some(0.75))); // used: bar and tick both count from the start
        assert_eq!(shown(&win(300, 100.0, None), true, NOW), (0.0, None));
    }
    #[test] fn labels_follow_language() {
        let w = |g: Option<&str>, m| UsageWindow { group: g.map(Into::into), minutes: m, remaining: 50.0, resets_at: None };
        crate::i18n::set(crate::i18n::Lang::En);
        assert_eq!(label(&w(None, 10080)), "Weekly");
        assert_eq!(label(&w(Some("Claude and GPT models"), 10080)), "Other Weekly");
        assert_eq!(fmt_reset(None, NOW), "Not used");
        crate::i18n::set(crate::i18n::Lang::Ja);
        assert_eq!(label(&w(Some("Gemini"), 300)), "Gemini 5h");
        assert_eq!(ago(NOW - 5 * M, NOW), "5分前");
        crate::i18n::set(crate::i18n::Lang::Ko);
        assert_eq!(label(&w(Some("Claude and GPT models"), 10080)), "외부 모델 주간");
    }
}

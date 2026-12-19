use crate::model::{ProviderUsage, Status};
use crate::{agy, claude, codex, proc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const IDS: [&str; 3] = ["claude", "codex", "agy"];
const MIN_INTERVAL: [u32; 3] = [2, 2, 2];
const COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub enum View { #[default] List, Line }

#[derive(Serialize, Clone, Debug)]
pub struct Settings {
    pub view: View,
    pub locked: bool,
    pub pos: Option<(i32, i32)>,
    pub capture_hidden: bool,
    pub show_used: bool,        // % used instead of % remaining
    pub lowest_only: bool,      // line / taskbar: one gauge per agent, the one with less left
    pub interval_min: [u32; 3], // claude, codex, agy
    pub show: [bool; 8],        // claude, codex, agy, cpu, mem, gpu, net, vram (vram last: added after net)
    pub taskbar: bool,          // live inside the taskbar instead of floating
    pub taskbar_left: bool,     // taskbar: at its left end instead of next to the tray
    pub auto_update: bool,      // install new GitHub releases by itself
    pub lang: Option<String>,   // "ko" | "en" | "ja" | "zh"; None = Windows display language
}

impl Default for Settings {
    fn default() -> Self {
        Settings { view: View::List, locked: false, pos: None, capture_hidden: false, show_used: false, lowest_only: false, interval_min: [15, 5, 5], show: [true, true, true, true, true, false, false, false], taskbar: false, taskbar_left: false, auto_update: true, lang: None }
    }
}

/// `%APPDATA%\ai-usage` — settings file and working folder for child processes.
pub fn app_dir() -> PathBuf {
    std::env::var_os("APPDATA").map_or_else(std::env::temp_dir, PathBuf::from).join("ai-usage")
}

impl Settings {
    pub fn load() -> Self {
        let p = app_dir().join("settings.json");
        match std::fs::metadata(&p) {
            Ok(m) if m.len() <= 64 * 1024 => std::fs::read(&p).map(|b| Self::parse(&b)).unwrap_or_default(),
            _ => Settings::default(),
        }
    }

    /// Each field falls back to its own default, so one bad value doesn't reset the rest.
    pub fn parse(b: &[u8]) -> Self {
        let mut s = Settings::default();
        let Ok(serde_json::Value::Object(o)) = serde_json::from_slice(b) else { return s };
        fn take<T: serde::de::DeserializeOwned>(o: &serde_json::Map<String, serde_json::Value>, k: &str, into: &mut T) {
            if let Some(v) = o.get(k).and_then(|v| T::deserialize(v).ok()) {
                *into = v;
            }
        }
        take(&o, "view", &mut s.view);
        take(&o, "locked", &mut s.locked);
        take(&o, "pos", &mut s.pos);
        take(&o, "capture_hidden", &mut s.capture_hidden);
        take(&o, "interval_min", &mut s.interval_min);
        // a file from v0.5.5 or older (no taskbar_left yet) holds agy's old 15 min default: move it to 5, once
        if !o.contains_key("taskbar_left") && s.interval_min[2] == 15 {
            s.interval_min[2] = 5;
        }
        // older files lack the newer rows (GPU, network, VRAM): those keep their default, off
        if let Some(Ok(v)) = o.get("show").map(Vec::<bool>::deserialize)
            && (5..=8).contains(&v.len())
        {
            s.show[..v.len()].copy_from_slice(&v);
        }
        take(&o, "show_used", &mut s.show_used);
        take(&o, "lowest_only", &mut s.lowest_only);
        take(&o, "lang", &mut s.lang);
        take(&o, "taskbar", &mut s.taskbar);
        take(&o, "taskbar_left", &mut s.taskbar_left);
        take(&o, "auto_update", &mut s.auto_update);
        s
    }

    /// Write to a temp file then swap it in, so a crash mid-write keeps the old settings.
    pub fn save(&self) {
        let dir = app_dir();
        let tmp = dir.join("settings.json.tmp");
        let ok = std::fs::create_dir_all(&dir).is_ok()
            && serde_json::to_vec_pretty(self).is_ok_and(|b| std::fs::write(&tmp, b).is_ok());
        if ok {
            let _ = std::fs::rename(&tmp, dir.join("settings.json"));
        }
    }

    /// 0 → manual only; otherwise at least the per-agent minimum.
    pub fn interval(&self, i: usize) -> Option<Duration> {
        let m = *self.interval_min.get(i)?;
        (m != 0).then(|| Duration::from_secs(60 * u64::from(m.max(MIN_INTERVAL.get(i).copied().unwrap_or(2)))))
    }
}

/// A failed refresh keeps the last good values; only the status changes.
pub fn merge(old: &ProviderUsage, new: ProviderUsage) -> ProviderUsage {
    if new.status == Status::Ok || new.status == Status::NotInstalled {
        return new;
    }
    ProviderUsage { windows: old.windows.clone(), plan: new.plan.or_else(|| old.plan.clone()), fetched_at: old.fetched_at, ..new }
}

fn log_line(t: &windows::Win32::Foundation::SYSTEMTIME, what: &str) -> String {
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02} v{} {what}\n", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, env!("CARGO_PKG_VERSION"))
}

/// One line per start / exit in `exit.log`: a start with no exit line before the next start means a forced kill.
pub fn log_event(what: &str) {
    use std::io::Write;
    let p = app_dir().join("exit.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 64 * 1024) {
        let _ = std::fs::remove_file(&p); // shortcut: old history is dropped at 64 KB, enough for months of lines
    }
    let line = log_line(&unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }, what);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Forget executables that were deleted (uninstall without a PATH change). True if any went.
pub fn drop_vanished(paths: &mut [Option<std::path::PathBuf>; 3]) -> bool {
    let mut gone = false;
    for p in paths.iter_mut().filter(|p| p.as_ref().is_some_and(|x| !x.is_file())) {
        *p = None;
        gone = true;
    }
    gone
}

/// How long to leave Claude alone after a 429: the server's Retry-After, kept within 1 min..24 h; 15 min if absent.
pub fn backoff(retry_after: Option<u64>) -> Duration {
    Duration::from_secs(retry_after.map_or(15 * 60, |s| s.clamp(60, 24 * 3600)))
}

pub fn due(last: Option<Instant>, interval: Option<Duration>, now: Instant, woke: bool) -> bool {
    match (last, interval) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(_), Some(_)) if woke => true,
        (Some(l), Some(i)) => now.saturating_duration_since(l) >= i,
    }
}

pub fn cooled_down(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|l| now.saturating_duration_since(l) >= COOLDOWN)
}

/// What the UI and tooltip show: installed agents the user has turned on, in claude/codex/agy order.
pub fn visible<'a>(ps: &'a [ProviderUsage], show: &[bool; 8]) -> Vec<&'a ProviderUsage> {
    ps.iter().enumerate().filter(|(i, p)| p.status != Status::NotInstalled && show.get(*i) == Some(&true)).map(|(_, p)| p).collect()
}

pub fn top_right(work: (i32, i32, i32, i32), size: (i32, i32), scale: f32) -> (i32, i32) {
    let inset = (24.0 * scale).round() as i32;
    (work.2 - size.0 - inset, work.1 + inset)
}

/// Where the bar sits inside the taskbar (screen rect `tb`), in taskbar client coords, centred vertically:
/// `left` puts it at the taskbar's left end if it fits before the task buttons (`tasks` = their left, right);
/// otherwise its right edge sits `gap` left of the tray. None if it would run into the task buttons.
pub fn taskbar_slot(tb: (i32, i32, i32, i32), tray_left: i32, tasks: (i32, i32), (w, h): (i32, i32), gap: i32, left: bool) -> Option<(i32, i32)> {
    let y = (tb.3 - tb.1 - h) / 2;
    if left && tb.0 + gap + w + gap <= tasks.0 {
        return Some((gap, y));
    }
    let x = tray_left - gap - w;
    (x >= tasks.1 + gap).then_some((x - tb.0, y))
}

// Pending wake-up reasons, OR-ed together so none is lost while a fetch runs.
const REFRESH: u8 = 1;
const RESUME: u8 = 2;
const RESCAN: u8 = 4;
const SHOW: u8 = 8;
const QUIT: u8 = 16;

pub struct Shared {
    pub providers: Mutex<Vec<ProviderUsage>>,
    show: Mutex<[bool; 8]>,
    wake: Mutex<u8>,
    cv: Condvar,
}

impl Shared {
    pub fn new(show: [bool; 8]) -> Arc<Shared> {
        let ps = IDS.iter().map(|id| ProviderUsage::new(id, Status::Ok)).collect();
        Arc::new(Shared { providers: Mutex::new(ps), show: Mutex::new(show), wake: Mutex::new(0), cv: Condvar::new() })
    }
    fn signal(&self, w: u8) {
        if let Ok(mut g) = self.wake.lock() {
            *g |= w;
            self.cv.notify_one();
        }
    }
    pub fn refresh(&self) { self.signal(REFRESH) }
    pub fn resume(&self) { self.signal(RESUME) }
    pub fn rescan(&self) { self.signal(RESCAN) }
    pub fn quit(&self) { self.signal(QUIT) }
    pub fn set_show(&self, show: [bool; 8]) {
        if let Ok(mut g) = self.show.lock() { *g = show; }
        self.signal(SHOW)
    }
    pub fn snapshot(&self) -> Vec<ProviderUsage> {
        self.providers.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// The collector thread (spec 5.2): one fetch per due agent, results merged and announced via `notify`.
pub fn start(shared: Arc<Shared>, settings: Settings, notify: impl Fn() + Send + 'static) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let cwd = app_dir();
        let _ = std::fs::create_dir_all(&cwd);
        let find = |i: usize| proc::find_exe(IDS[i], &proc::registry_path());
        let mut paths: [Option<PathBuf>; 3] = std::array::from_fn(find);
        let ua_of = |p: &Option<PathBuf>| p.as_ref().and_then(|p| proc::output(p, &["--version"], &cwd, Duration::from_secs(5)).ok())
            .map_or_else(|| claude::user_agent(""), |v| claude::user_agent(&v));
        let mut ua = ua_of(&paths[0]);
        let mut last: [Option<Instant>; 3] = [None; 3];
        let mut hold: [Option<Instant>; 3] = [None; 3];
        let mut retry = [false; 3];
        // plan name ("Ultra") from the profile: once a day, an hour after a failure
        let (mut plan, mut plan_next): (Option<String>, Option<Instant>) = (None, None); // a fetch right after resume often beats the network; try once more next tick
        let mut shown = shared.show.lock().map(|g| *g).unwrap_or([true; 8]);
        let mut last_rescan: Option<Instant> = None;
        let mut reason = 0u8;
        loop {
            let now = Instant::now();
            if reason & RESCAN != 0 && last_rescan.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(5)) {
                reason &= !RESCAN; // rate-limit WM_SETTINGCHANGE storms
            }
            let show = shared.show.lock().map(|g| *g).unwrap_or([true; 8]);
            let mut forced = [false; 3];
            // drop vanished exes (3 stats), then look again for missing ones
            drop_vanished(&mut paths);
            if paths.iter().any(Option::is_none) || reason & RESCAN != 0 {
                last_rescan = Some(now);
                let path = proc::registry_path();
                for (i, p) in paths.iter_mut().enumerate() {
                    if p.is_none() {
                        let found = proc::find_exe(IDS[i], &path);
                        forced[i] = p.is_none() && found.is_some();
                        *p = found;
                    }
                }
                if forced[0] {
                    ua = ua_of(&paths[0]); // claude installed after start: use its real version
                }
            }
            for i in 0..3 {
                let installed = paths[i].is_some() || (i == 0 && claude::has_creds());
                let p = shared.providers.lock().ok().and_then(|g| g.get(i).cloned());
                let Some(old) = p else { continue };
                if !installed {
                    if old.status != Status::NotInstalled {
                        set(&shared, i, ProviderUsage::new(IDS[i], Status::NotInstalled));
                        notify();
                    }
                    continue;
                }
                if !show[i] || hold[i].is_some_and(|h| now < h) {
                    continue;
                }
                let go = forced[i] || std::mem::take(&mut retry[i]) || old.status == Status::NotInstalled
                    || (reason & REFRESH != 0 && cooled_down(last[i], now))
                    || (reason & SHOW != 0 && !shown[i] && cooled_down(last[i], now))
                    || due(last[i], settings.interval(i), now, reason & RESUME != 0 && cooled_down(last[i], now));
                if !go {
                    continue;
                }
                last[i] = Some(Instant::now());
                let want_plan = plan_next.is_none_or(|t| now >= t);
                let (mut new, limited) = match i {
                    0 => {
                        let (u, l, p) = claude::fetch(&ua, want_plan);
                        if want_plan && u.status == Status::Ok {
                            plan_next = Some(Instant::now() + if p.is_some() { Duration::from_secs(24 * 3600) } else { Duration::from_secs(3600) });
                            plan = p.or(plan);
                        }
                        (u, l)
                    }
                    1 => (codex::fetch(paths[1].as_deref(), &cwd), None),
                    _ => (agy::fetch(paths[2].as_deref(), &cwd), None),
                };
                if i == 0 && plan.is_some() {
                    new.plan = plan.clone(); // display name beats the credentials file's "max"
                }
                hold[i] = limited.map(|ra| Instant::now() + backoff(ra));
                retry[i] = reason & RESUME != 0 && new.status == Status::Error && limited.is_none();
                set(&shared, i, merge(&old, new));
                notify();
            }
            shown = show;
            // sleep until the next 30 s tick or a wake-up
            let Ok(g) = shared.wake.lock() else { return };
            let Ok((mut g, _)) = shared.cv.wait_timeout_while(g, COOLDOWN, |w| *w == 0) else { return };
            reason = std::mem::take(&mut *g);
            if reason & QUIT != 0 {
                return;
            }
        }
    })
}

fn set(shared: &Shared, i: usize, p: ProviderUsage) {
    if let Ok(mut g) = shared.providers.lock() {
        if let Some(slot) = g.get_mut(i) { *slot = p; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Status, UsageWindow};
    #[test] fn interval_clamps() {
        let s = Settings { interval_min: [1, 0, 3], ..Default::default() };
        assert_eq!(s.interval(0), Some(Duration::from_secs(120)));
        assert_eq!(s.interval(1), None);
        assert_eq!(s.interval(2), Some(Duration::from_secs(180)));
    }
    #[test] fn old_default_agy_interval_moves_to_5() {
        // settings saved by v0.5.5 or older hold the old default, which nobody could change in the menu
        assert_eq!(Settings::parse(br#"{"interval_min":[5,5,15]}"#).interval_min, [5, 5, 5]);
        assert_eq!(Settings::parse(br#"{"interval_min":[15,5,30]}"#).interval_min, [15, 5, 30]);
        // a newer file: 15 was chosen on purpose
        assert_eq!(Settings::parse(br#"{"interval_min":[15,5,15],"taskbar_left":false}"#).interval_min, [15, 5, 15]);
    }
    #[test] fn bad_settings_file_uses_defaults() { let s = Settings::parse(br#"{"interval_min":"x"}"#); assert_eq!(s.interval_min, [15, 5, 5]); }
    #[test] fn merge_keeps_old_values_on_failure() {
        let old = ProviderUsage { id: "claude", plan: Some("Max".into()), windows: vec![UsageWindow { group: None, minutes: 300, remaining: 72.0, resets_at: None }], status: Status::Ok, fetched_at: Some(1) };
        let new = ProviderUsage { id: "claude", plan: None, windows: vec![], status: Status::TokenExpired, fetched_at: None };
        let m = merge(&old, new);
        assert_eq!((m.status, m.windows.len(), m.fetched_at, m.plan.as_deref()), (Status::TokenExpired, 1, Some(1), Some("Max")));
    }
    #[test] fn due_after_wake() {
        let now = Instant::now(); let five = Some(Duration::from_secs(300));
        assert!(due(Some(now), five, now, true));
        assert!(!due(Some(now), five, now, false));
        assert!(!due(Some(now), None, now, true));   // 수동 전용은 깨어나도 안 부름
        assert!(due(None, five, now, false));        // 처음은 바로
        assert!(due(None, None, now, false));        // 수동 전용도 시작 시 한 번
    }
    #[test] fn visible_hides_not_installed() {
        let p = |id, status| ProviderUsage { id, plan: None, windows: vec![], status, fetched_at: None };
        let ps = [p("claude", Status::Ok), p("codex", Status::NotInstalled), p("agy", Status::TokenExpired)];
        assert_eq!(visible(&ps, &[true; 8]).iter().map(|p| p.id).collect::<Vec<_>>(), ["claude", "agy"]);
    }
    #[test] fn reenable_respects_30s() {
        let now = Instant::now();
        assert!(!cooled_down(Some(now), now + Duration::from_secs(29)));
        assert!(cooled_down(Some(now), now + Duration::from_secs(30)));
        assert!(cooled_down(None, now));
    }
    #[test] fn visible_respects_show() {
        let p = |id| ProviderUsage { id, plan: None, windows: vec![], status: Status::Ok, fetched_at: None };
        let ps = [p("claude"), p("codex"), p("agy")];
        assert_eq!(visible(&ps, &[true, false, true, true, true, true, true, true]).iter().map(|p| p.id).collect::<Vec<_>>(), ["claude", "agy"]);
    }
    #[test] fn old_settings_file_uses_default_show() { let s = Settings::parse(br#"{"view":"line"}"#); assert_eq!(s.show, Settings::default().show); }
    #[test] fn top_right_inset() {
        assert_eq!(top_right((0, 0, 1920, 1040), (344, 200), 1.0), (1920 - 344 - 24, 24));
        assert_eq!(top_right((0, 0, 3840, 2080), (688, 400), 2.0), (3840 - 688 - 48, 48)); // inset scales with DPI
    }
    #[test] fn vanished_exe_dropped() {
        let f = std::env::temp_dir().join("ai-usage-vanish.exe");
        std::fs::write(&f, b"").unwrap();
        let mut paths = [Some(f.clone()), None, Some(f.clone())];
        assert!(!drop_vanished(&mut paths));
        std::fs::remove_file(&f).unwrap();
        assert!(drop_vanished(&mut paths));
        assert_eq!(paths, [None, None, None]);
    }
    #[test] fn bad_field_keeps_others() {
        let s = Settings::parse(br#"{"view":"line","pos":[10,20],"locked":true,"interval_min":"oops","show":[true,false]}"#);
        assert_eq!((s.view, s.pos, s.locked), (View::Line, Some((10, 20)), true));
        assert_eq!(s.interval_min, [15, 5, 5]); // bad value → its own default
        assert_eq!(s.show, Settings::default().show); // wrong length → default
        assert_eq!(Settings::parse(b"not json").view, View::List);
    }
    #[test] fn signals_accumulate() {
        let s = Shared::new([true; 8]);
        s.refresh();
        s.rescan(); // a later signal must not erase the pending refresh
        let w = *s.wake.lock().unwrap();
        assert!(w & REFRESH != 0 && w & RESCAN != 0);
    }
    #[test] fn backoff_follows_retry_after() {
        assert_eq!(backoff(Some(3037)), Duration::from_secs(3037)); // what the server asked for
        assert_eq!(backoff(None), Duration::from_secs(15 * 60));    // no header → 15 min
        assert_eq!(backoff(Some(1)), Duration::from_secs(60));      // at least 1 min
        assert_eq!(backoff(Some(u64::MAX)), Duration::from_secs(24 * 3600)); // at most 24 h
    }
    #[test] fn show_used_saved() {
        assert!(!Settings::default().show_used); // remaining is the default
        assert!(Settings::parse(br#"{"show_used":true}"#).show_used);
    }
    #[test] fn show_gains_gpu() {
        assert_eq!(Settings::default().show, [true, true, true, true, true, false, false, false]); // PC: only CPU and memory
        // a v0.5.6 file has 5 entries: keep them, GPU off
        assert_eq!(Settings::parse(br#"{"show":[true,false,true,false,true]}"#).show, [true, false, true, false, true, false, false, false]); // newer rows stay off
        assert!(!Settings::parse(br#"{"show":[true,true,true,true,true,false]}"#).show[5]);
        // a v0.5.7 file has 6 entries: keep them, network off
        assert!(Settings::parse(br#"{"show":[true,true,true,true,true,true]}"#).show[5]); // GPU turned on in v0.5.7 stays on
        assert!(!Settings::parse(br#"{"show":[true,true,true,true,true,true,false]}"#).show[6]);
        // a v0.5.8 file has 7 entries: VRAM (now its own item) starts off
        assert!(!Settings::parse(br#"{"show":[true,true,true,true,true,true,true]}"#).show[7]);
        assert!(Settings::parse(br#"{"show":[true,true,true,true,true,true,true,true]}"#).show[7]);
    }
    #[test] fn lowest_only_saved() {
        assert!(!Settings::default().lowest_only); // both gauges by default
        assert!(Settings::parse(br#"{"lowest_only":true}"#).lowest_only);
    }
    #[test] fn log_line_format() {
        use windows::Win32::Foundation::SYSTEMTIME;
        let t = SYSTEMTIME { wYear: 2026, wMonth: 12, wDay: 9, wHour: 7, wMinute: 5, wSecond: 3, ..Default::default() };
        assert_eq!(log_line(&t, "exit: menu"), format!("2026-12-09 07:05:03 v{} exit: menu\n", env!("CARGO_PKG_VERSION")));
    }
    #[test] fn lang_saved() {
        assert_eq!(Settings::default().lang, None); // follow Windows
        assert_eq!(Settings::parse(br#"{"lang":"ja"}"#).lang.as_deref(), Some("ja"));
    }
    #[test] fn taskbar_slot_left_of_tray() {
        let tb = (0, 1392, 5120, 1440); // 48 px taskbar, screen coords
        // right edge 8 px left of the tray, centred vertically; result in taskbar client coords
        assert_eq!(taskbar_slot(tb, 4882, (1988, 2693), (584, 36), 8, false), Some((4882 - 8 - 584, 6)));
        // would run into the task buttons → no slot
        assert_eq!(taskbar_slot(tb, 3000, (1988, 2693), (584, 36), 8, false), None);
        assert!(Settings::parse(br#"{"taskbar":true}"#).taskbar);
        assert!(!Settings::default().taskbar);
    }
    #[test] fn taskbar_slot_left_end() {
        let tb = (0, 1392, 5120, 1440);
        // centred icons (Start at 1988): left end of the taskbar
        assert_eq!(taskbar_slot(tb, 4882, (1988, 2693), (584, 36), 8, true), Some((8, 6)));
        // left-aligned icons (Start at 0): no room on the left, falls back next to the tray
        assert_eq!(taskbar_slot(tb, 4882, (0, 1200), (584, 36), 8, true), Some((4882 - 8 - 584, 6)));
        assert!(Settings::parse(br#"{"taskbar_left":true}"#).taskbar_left);
        assert!(!Settings::default().taskbar_left);
    }
}

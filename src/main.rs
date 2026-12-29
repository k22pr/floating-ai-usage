#![windows_subsystem = "windows"]
mod agy;
mod claude;
mod codex;
mod fmt;
mod http;
mod i18n;
mod model;
mod proc;
mod state;
mod sys;
mod ui;
mod update;

use i18n::{Lang, T, t, tf};
use model::{ProviderUsage, Status};
use state::{Settings, Shared, View};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::Instant;
use ui::{Anim, Built, Gfx, Hit, Kind, Pc, Surface};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const TRAY_WHITE: &[u8] = include_bytes!("../assets/tray-white.png");
const TRAY_BLACK: &[u8] = include_bytes!("../assets/tray-black.png");
const WM_TRAY: u32 = WM_APP + 1;
const WM_APP_DATA: u32 = WM_APP + 2;
const WM_APP_SHOW: u32 = WM_APP + 3;
const WM_APP_PAINT: u32 = WM_APP + 4; // the taskbar bar is layered: no WM_PAINT, so repaints are posted
const WM_APP_UPDATE: u32 = WM_APP + 5; // a newer, verified exe is staged: swap and restart
const ID_QUIT: usize = 1;
const ID_REFRESH: usize = 2;
const ID_VIEW: usize = 3;
const ID_LOCK: usize = 4;
const ID_AUTO: usize = 5;
const ID_CAPTURE: usize = 6;
const ID_USED: usize = 7;
const ID_TASKBAR: usize = 8;
const ID_UPDATE: usize = 9;
const ID_LOWEST: usize = 30;
const ID_TB_LEFT: usize = 31;
const ID_SETTINGS: usize = 32;
const ID_VERSION: usize = 33;
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const ID_SHOW: usize = 10; // 10..=17: settings.show order (claude, codex, agy, cpu, mem, gpu, net, vram)
const ID_LANG: usize = 20; // 20..=23: i18n::ALL
const HOTKEY_LOCK: i32 = 1;
const T_MINUTE: usize = 1;
const T_PC: usize = 2;
const T_ANIM: usize = 3;
const T_BAR: usize = 4; // re-place the bar: tray width changes as icons come and go

struct App {
    gfx: Gfx,
    main: HWND,
    detail: HWND,
    surf: Surface,
    surf_detail: Surface,
    bar: Option<HWND>, // taskbar mode: layered child of Shell_TrayWnd; `main` stays hidden
    surf_bar: ui::Layered,
    anim: Anim,
    shared: Arc<Shared>,
    settings: Settings,
    vis: Vec<ProviderUsage>,
    note: Option<&'static str>,
    built: Option<Built>,
    hover: bool,
    seg: Option<usize>,
    drag: Option<(POINT, POINT, bool)>, // cursor at press, window origin, moved
    cpu_prev: Option<sys::CpuTimes>,
    gpu: Option<Option<sys::Gpu>>, // None = not looked for yet, Some(None) = no readable GPU
    net_prev: Option<((u64, u64), Instant)>,
    pc: Pc,
}

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static MAIN: AtomicIsize = AtomicIsize::new(0);
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

fn is_main(hwnd: HWND) -> bool {
    hwnd.0 as isize == MAIN.load(Ordering::Relaxed)
}

thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
}

fn scale(hwnd: HWND) -> f32 {
    unsafe { GetDpiForWindow(hwnd) as f32 / 96.0 }
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe { let _ = GetWindowRect(hwnd, &mut r); }
    r
}

fn work_area(r: &RECT) -> RECT {
    unsafe {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromRect(r, MONITOR_DEFAULTTONEAREST), &mut mi);
        mi.rcWork
    }
}

/// Spec 5.4 "창 생성": popup, no taskbar/Alt+Tab, never activated, Acrylic backdrop.
fn create_window(ex_style: WINDOW_EX_STYLE) -> Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            ex_style | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            // created off screen: DWM draws a never-shown window's rounded frame (a small ring) where it sits
            w!("ai-usage"), w!("AI usage"), WS_POPUP, -32000, -32000, 1, 1, None, None, Some(hinst.into()), None)?;
        DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 })?;
        let set = |attr: DWMWINDOWATTRIBUTE, v: u32| {
            let _ = DwmSetWindowAttribute(hwnd, attr, &v as *const u32 as _, 4);
        };
        set(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        set(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW.0 as u32);
        set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32);
        set(DWMWA_BORDER_COLOR, 0x0030_2e2e); // COLORREF is 0x00BBGGRR → #2e2e30
        SendMessageW(hwnd, WM_NCACTIVATE, Some(WPARAM(1)), Some(LPARAM(0)));
        Ok(hwnd)
    }
}

/// A Windows notification from the tray icon.
fn notify(hwnd: HWND, text: &str) {
    let mut nid = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, uFlags: NIF_INFO, dwInfoFlags: NIIF_INFO, ..Default::default() };
    for (d, s) in nid.szInfo.iter_mut().take(255).zip(text.encode_utf16()) {
        *d = s;
    }
    for (d, s) in nid.szInfoTitle.iter_mut().take(63).zip(t(T::AppName).encode_utf16()) {
        *d = s;
    }
    unsafe { let _ = Shell_NotifyIconW(NIM_MODIFY, &nid); }
}

fn tray(hwnd: HWND, msg: NOTIFY_ICON_MESSAGE, tip: &str) {
    fn icon(png: &[u8]) -> HICON {
        unsafe { CreateIconFromResourceEx(png, true, 0x0003_0000, 32, 32, LR_DEFAULTCOLOR).unwrap_or_default() }
    }
    thread_local! { static ICONS: (HICON, HICON) = (icon(TRAY_WHITE), icon(TRAY_BLACK)); }
    let (white, black) = ICONS.with(|i| *i);
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: if light_taskbar() { black } else { white },
        ..Default::default()
    };
    for (d, s) in nid.szTip.iter_mut().take(127).zip(tip.encode_utf16()) {
        *d = s;
    }
    unsafe { let _ = Shell_NotifyIconW(msg, &nid); }
}

fn exe_path() -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Autostart is on when HKCU Run\ai-usage points at this exe.
fn autostart() -> bool {
    let mut buf = [0u16; 1100];
    let mut len = (buf.len() * 2) as u32;
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("ai-usage"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) }.is_ok();
    ok && String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]) == format!("\"{}\"", exe_path())
}

fn set_autostart(on: bool) {
    unsafe {
        if on {
            let v: Vec<u16> = format!("\"{}\"", exe_path()).encode_utf16().chain([0]).collect();
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("ai-usage"), REG_SZ.0, Some(v.as_ptr() as _), (v.len() * 2) as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("ai-usage"));
        }
    }
}

fn set_locked(hwnd: HWND, locked: bool) {
    unsafe {
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let lock = WS_EX_LAYERED | WS_EX_TRANSPARENT;
        let ex = if locked { ex | lock } else { ex & !lock };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex.0 as isize);
        if locked {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

impl App {
    fn pc_on(&self) -> bool {
        self.settings.show[3..8].contains(&true)
    }

    fn pc(&self) -> Option<Pc> {
        let found = !matches!(self.gpu, Some(None));
        let gpu = self.settings.show[5] && found;
        self.pc_on().then(|| Pc {
            cpu: self.settings.show[3].then_some(self.pc.cpu.flatten()),
            mem: self.settings.show[4].then_some(self.pc.mem).flatten(),
            gpu: gpu.then_some(self.pc.gpu.flatten()),
            vram: self.pc.vram.filter(|_| self.settings.show[7] && found),
            net: self.settings.show[6].then_some(self.pc.net.flatten()),
        })
    }

    /// New data or settings: recompute what is visible, resize the window to its content, repaint.
    fn relayout(&mut self) {
        let ps = self.shared.snapshot();
        self.vis = state::visible(&ps, &self.settings.show).into_iter().cloned().collect();
        self.note = if ps.iter().all(|p| p.status == Status::NotInstalled) {
            Some(t(T::NoAgents))
        } else if self.vis.is_empty() && !self.pc_on() {
            Some(t(T::NothingShown))
        } else {
            None
        };
        let tip = self.vis.iter().map(|p| match fmt::line_windows(p, true).into_iter().next() {
            Some(w) => format!("{} {}%{}", fmt::name(p.id, true), fmt::shown(w, self.settings.show_used, 0).0.round(), if self.settings.show_used { t(T::UsedSuffix) } else { "" }),
            None => format!("{} {}", fmt::name(p.id, true), fmt::err_text(p.status, true).unwrap_or("…")),
        });
        let tip = tip.collect::<Vec<_>>().join(" · ");
        tray(self.main, NIM_MODIFY, if tip.is_empty() { t(T::AppName) } else { &tip });
        let kind = Kind::Main { view: self.view(), ps: &self.vis, pc: self.pc(), note: self.note };
        let Ok(b) = self.gfx.build(&kind, model::now_ms(), self.hover && self.bar.is_none(), None) else { return };
        let s = scale(self.content());
        let (w, h) = ((b.size.0 * s).ceil() as i32, (b.size.1 * s).ceil() as i32);
        if self.bar.is_some() {
            self.place_bar(Some((w, h)));
        } else {
            self.place_main(w, h, s);
        }
        match self.seg {
            Some(i) if i < self.vis.len() && self.view() == View::Line => self.show_detail(i),
            _ => self.hide_detail(),
        }
        self.invalidate();
        unsafe { let _ = InvalidateRect(Some(self.detail), None, false); }
    }

    fn view(&self) -> View {
        if self.bar.is_some() { View::Line } else { self.settings.view }
    }

    /// The window showing the usage: the taskbar bar in taskbar mode, else the floating widget.
    fn content(&self) -> HWND {
        self.bar.unwrap_or(self.main)
    }

    /// Hover only shows the toggle button on the floating widget. The bar draws nothing for it, and
    /// repainting it (UpdateLayeredWindow) under the cursor fires WM_MOUSELEAVE, which hid the detail again.
    fn repaint_hover(&self) {
        if self.bar.is_none() { self.invalidate() }
    }

    fn invalidate(&self) {
        unsafe {
            match self.bar {
                Some(b) => { let _ = PostMessageW(Some(b), WM_APP_PAINT, WPARAM(0), LPARAM(0)); }
                None => { let _ = InvalidateRect(Some(self.main), None, false); }
            }
        }
    }

    /// Inside the taskbar, just left of the tray (or at its left end), on top of Explorer's own children. `size` None keeps the current size.
    fn place_bar(&self, size: Option<(i32, i32)>) {
        let Some(bar) = self.bar else { return };
        let r = window_rect(bar);
        let size = size.unwrap_or((r.right - r.left, r.bottom - r.top));
        let Some((tb, tray_left, tasks)) = taskbar_layout() else { return };
        let gap = (8.0 * scale(bar)).round() as i32;
        unsafe {
            match state::taskbar_slot((tb.left, tb.top, tb.right, tb.bottom), tray_left, tasks, size, gap, self.settings.taskbar_left) {
                Some((x, y)) => { let _ = SetWindowPos(bar, Some(HWND_TOP), x, y, size.0, size.1, SWP_NOACTIVATE); }
                // no room: park it outside the taskbar (clipped, takes no clicks); not SW_HIDE, the tray toggle keys off visibility
                None => { let _ = SetWindowPos(bar, None, -size.0 - 1, 0, size.0, size.1, SWP_NOZORDER | SWP_NOACTIVATE); }
            }
        }
    }

    fn set_taskbar(&mut self, on: bool) {
        unsafe {
            if let Some(b) = self.bar.take() {
                let _ = KillTimer(Some(self.main), T_BAR);
                let _ = DestroyWindow(b);
            }
            self.surf_bar = ui::Layered::default();
            self.hide_detail();
            self.bar = if on { create_bar() } else { None };
            self.gfx.compact = self.bar.is_some();
            self.settings.taskbar = on; // the choice, not the result: startup / TaskbarCreated retry if Explorer wasn't ready
            if self.bar.is_some() {
                // park the hidden widget off screen: DWM kept drawing its rounded frame's shadow where it sat
                let _ = SetWindowPos(self.main, None, -32000, -32000, 1, 1, SWP_NOZORDER | SWP_NOACTIVATE | SWP_HIDEWINDOW);
                let _ = KillTimer(Some(self.main), T_ANIM);
                SetTimer(Some(self.main), T_BAR, 2000, None);
            } else {
                // back from the parking spot to the saved place (or top-right) before relayout sizes it
                let (x, y) = self.settings.pos.unwrap_or((0, 0));
                let _ = SetWindowPos(self.main, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                let _ = ShowWindow(self.main, SW_SHOWNOACTIVATE);
            }
        }
        self.update_pc_timer();
        self.relayout();
    }

    fn place_main(&self, w: i32, h: i32, s: f32) {
        let r = window_rect(self.main);
        let wa = work_area(&r);
        // never dragged: stay anchored top-right at the real size; else keep the spot, pulled back on screen
        let (x, y) = match self.settings.pos {
            None => state::top_right((wa.left, wa.top, wa.right, wa.bottom), (w, h), s),
            Some(_) => (r.left.min(wa.right - w).max(wa.left), r.top.min(wa.bottom - h).max(wa.top)),
        };
        if (r.left, r.top, r.right - r.left, r.bottom - r.top) != (x, y, w, h) {
            unsafe { let _ = SetWindowPos(self.main, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE); }
        }
    }

    fn hide_detail(&mut self) {
        self.seg = None;
        unsafe { let _ = ShowWindow(self.detail, SW_HIDE); }
    }

    /// Spec 5.4 detail window: under the segment, never past the widget's right edge, above it if no room below.
    fn show_detail(&mut self, i: usize) {
        let (Some(p), Some(seg)) = (self.vis.get(i), self.built.as_ref().and_then(|b| b.rect(Hit::Seg(i)))) else { return };
        let Ok(b) = self.gfx.build(&Kind::Detail(p), model::now_ms(), false, None) else { return };
        let s = scale(self.content());
        let (w, h) = ((b.size.0 * s).ceil() as i32, (b.size.1 * s).ceil() as i32);
        let m = window_rect(self.content());
        let wa = work_area(&m);
        let x = (m.left + ((seg.left - 4.0) * s) as i32).min(m.right - w).max(wa.left);
        let gap = (8.0 * s) as i32;
        let y = if m.bottom + gap + h <= wa.bottom { m.bottom + gap } else { m.top - gap - h };
        self.seg = Some(i);
        unsafe {
            let _ = SetWindowPos(self.detail, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(self.detail), None, false);
        }
    }

    fn paint(&mut self, hwnd: HWND) {
        let now = model::now_ms();
        if hwnd == self.detail {
            if let Some(p) = self.seg.and_then(|i| self.vis.get(i)) {
                if let Ok(b) = self.gfx.build(&Kind::Detail(p), now, false, None) {
                    let _ = self.gfx.draw(&mut self.surf_detail, hwnd, &b, ui::TINT_DETAIL);
                }
            }
            return;
        }
        let kind = Kind::Main { view: self.view(), ps: &self.vis, pc: self.pc(), note: self.note };
        if let Ok(b) = self.gfx.build(&kind, now, self.hover && self.bar.is_none(), Some(&mut self.anim)) {
            let _ = if Some(hwnd) == self.bar {
                self.gfx.draw_layered(&mut self.surf_bar, hwnd, &b, if light_taskbar() { 0.85 } else { 1.5 / 255.0 })
            } else {
                self.gfx.draw(&mut self.surf, hwnd, &b, ui::TINT_MAIN)
            };
            unsafe {
                if b.moving {
                    SetTimer(Some(hwnd), T_ANIM, 16, None);
                } else {
                    let _ = KillTimer(Some(hwnd), T_ANIM);
                }
            }
            self.built = Some(b);
        }
    }

    /// 2 s PC sample; repaint only when a shown (rounded) value changes.
    fn sample_pc(&mut self) {
        let cur = sys::cpu_times();
        let cpu = self.cpu_prev.map(|p| sys::cpu_pct(p, cur));
        self.cpu_prev = Some(cur);
        // GPU only while it or its VRAM is shown; the first sample just sets the baseline, like the CPU's
        let gpu = match &mut self.gpu {
            _ if !self.settings.show[5] && !self.settings.show[7] => None,
            Some(g) => Some(g.as_mut().and_then(|g| g.sample())),
            None => {
                let g = sys::Gpu::find();
                self.gfx.gpu_name = g.as_ref().map(|g| g.name.clone()).unwrap_or_default();
                self.gpu = Some(g);
                Some(None)
            }
        };
        // network the same way: bytes since the previous sample, per second
        let net = match sys::net_bytes().filter(|_| self.settings.show[6]) {
            Some(cur) => {
                let r = self.net_prev.map(|(p, at)| sys::net_rate(p, cur, at.elapsed().as_secs_f64()));
                self.net_prev = Some((cur, Instant::now()));
                Some(r)
            }
            None => {
                self.net_prev = None;
                None
            }
        };
        let vram = self.gpu.as_ref().and_then(|g| g.as_ref()).filter(|_| self.settings.show[7]).and_then(|g| g.vram());
        let next = Pc { cpu: Some(cpu), mem: Some(sys::memory()), gpu, vram, net };
        let key = |p: &Pc| (p.cpu.flatten().map(|c| c.round() as i32), p.mem.map(|(u, t)| ((u * 100 / t.max(1)) as i32, sys::fmt_mem(u, t))), p.gpu.flatten().map(|c| c.round() as i32), p.vram.map(|(u, t)| ((u * 100 / t.max(1)) as i32, sys::fmt_mem(u, t))), p.net.flatten().map(|(d, u)| [sys::fmt_rate(d), sys::fmt_rate(u)]));
        // a row that appears or goes (VRAM's first reading, a counter that stops) changes the size: re-lay out
        let rows = |p: &Pc| (p.cpu.is_some(), p.mem.is_some(), p.gpu.is_some(), p.vram.is_some(), p.net.is_some());
        let (changed, resized) = (key(&next) != key(&self.pc), rows(&next) != rows(&self.pc));
        self.pc = next;
        if resized {
            self.relayout();
        } else if changed {
            self.invalidate();
        }
    }

    fn update_pc_timer(&mut self) {
        unsafe {
            if self.pc_on() && IsWindowVisible(self.content()).as_bool() {
                if self.cpu_prev.is_none() {
                    self.sample_pc();
                }
                SetTimer(Some(self.main), T_PC, 2000, None);
            } else {
                let _ = KillTimer(Some(self.main), T_PC);
                self.cpu_prev = None;
                self.gpu = None;
                self.net_prev = None;
                self.pc = Pc::default();
            }
        }
    }

    fn menu(&mut self, hwnd: HWND) {
        unsafe {
            let m = CreatePopupMenu().unwrap_or_default();
            let names = ["Claude", "Codex", "Antigravity", "CPU", t(T::Memory), "GPU", t(T::Network), "VRAM"];
            let ps = self.shared.snapshot();
            let item = |f, id, k: T| { let _ = AppendMenuW(m, f, id, &HSTRING::from(t(k))); };
            item(MF_STRING | MF_GRAYED, 0, T::MenuShow);
            for i in [0, 1, 2, 3, 4, 5, 7, 6] { // VRAM right under GPU
                let n = names[i];
                let mut f = MF_STRING;
                if self.settings.show[i] { f |= MF_CHECKED; }
                // not installed: still toggleable (so it stays hidden once installed), just labelled
                let label = if ps.get(i).is_some_and(|p| p.status == Status::NotInstalled) { format!("{n} ({})", t(T::NotInstalled)) } else { n.to_string() };
                let _ = AppendMenuW(m, f, ID_SHOW + i, &HSTRING::from(label));
            }
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
            let check = |on: bool| if on { MF_STRING | MF_CHECKED } else { MF_STRING };
            item(MF_STRING, ID_REFRESH, T::Refresh);
            let off = if self.bar.is_some() { MF_GRAYED } else { MENU_ITEM_FLAGS(0) }; // floating-only items
            item(MF_STRING | off, ID_VIEW, if self.settings.view == View::List { T::ToLine } else { T::ToList });
            item(check(self.settings.locked) | off, ID_LOCK, T::Lock);
            item(check(autostart()), ID_AUTO, T::Autostart);
            item(MF_STRING, ID_USED, if self.settings.show_used { T::ToRemaining } else { T::ToUsed });
            item(check(self.settings.lowest_only), ID_LOWEST, T::LowestOnly);
            item(check(self.settings.capture_hidden) | off, ID_CAPTURE, T::HideCapture);
            item(check(self.bar.is_some()), ID_TASKBAR, T::Taskbar);
            item(check(self.settings.taskbar_left) | if self.bar.is_some() { MENU_ITEM_FLAGS(0) } else { MF_GRAYED }, ID_TB_LEFT, T::TaskbarLeft);
            item(check(self.settings.auto_update), ID_UPDATE, T::AutoUpdate);
            let langs = CreatePopupMenu().unwrap_or_default();
            for (i, l) in i18n::ALL.into_iter().enumerate() {
                let _ = AppendMenuW(langs, check(l == i18n::get()), ID_LANG + i, &HSTRING::from(l.native()));
            }
            item(MF_STRING, ID_SETTINGS, T::OpenSettings);
            item(MF_POPUP, langs.0 as usize, T::Language); // the parent menu owns and destroys the submenu
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(m, MF_STRING, ID_VERSION, &HSTRING::from(format!("v{} · {}", env!("CARGO_PKG_VERSION"), t(T::CheckUpdate))));
            item(MF_STRING, ID_QUIT, T::Quit);
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd); // lets the menu close on an outside click
            self.hide_detail(); // the menu's modal loop can't reach App (borrowed), so settle hover state first
            let cmd = TrackPopupMenu(m, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, None, hwnd, None).0 as usize;
            let _ = DestroyMenu(m);
            self.hover = false; // WM_MOUSELEAVE / WM_APP_DATA sent during the menu were dropped
            match cmd {
                ID_QUIT => { exit_log("exit: menu Quit"); let _ = DestroyWindow(self.main); }
                ID_REFRESH => self.shared.refresh(),
                ID_VIEW => self.toggle_view(),
                ID_LOCK => self.toggle_lock(),
                ID_AUTO => set_autostart(!autostart()),
                ID_UPDATE => {
                    self.settings.auto_update = !self.settings.auto_update;
                    update::ENABLED.store(self.settings.auto_update, Ordering::Relaxed);
                    self.settings.save();
                }
                ID_TASKBAR => {
                    self.set_taskbar(self.bar.is_none());
                    self.settings.save();
                }
                ID_SETTINGS => open_settings(&self.settings),
                ID_VERSION => {
                    let h = self.main.0 as isize;
                    update::check_now(move |r| {
                        let wp = match r { Some(Some(_)) => 1, Some(None) => 2, None => 3 };
                        let _ = PostMessageW(Some(HWND(h as _)), WM_APP_UPDATE, WPARAM(wp), LPARAM(0));
                    });
                }
                ID_TB_LEFT => {
                    self.settings.taskbar_left ^= true;
                    self.settings.save();
                    self.place_bar(None);
                }
                ID_LOWEST => {
                    self.settings.lowest_only ^= true;
                    self.settings.save();
                    self.gfx.lowest = self.settings.lowest_only;
                }
                ID_USED => {
                    self.settings.show_used ^= true;
                    self.settings.save();
                    self.gfx.used = self.settings.show_used;
                }
                ID_CAPTURE => {
                    self.settings.capture_hidden ^= true;
                    self.settings.save();
                    self.apply_capture();
                }
                c if (ID_LANG..ID_LANG + 4).contains(&c) => {
                    let l = i18n::ALL[c - ID_LANG];
                    i18n::set(l);
                    self.settings.lang = Some(l.code().into());
                    self.settings.save();
                    let _ = self.gfx.relocale();
                }
                c if (ID_SHOW..ID_SHOW + 8).contains(&c) => {
                    self.settings.show[c - ID_SHOW] ^= true;
                    self.settings.save();
                    self.shared.set_show(self.settings.show);
                    self.update_pc_timer();
                    self.relayout();
                }
                _ => {}
            }
            if cmd != ID_QUIT {
                self.relayout();
            }
        }
    }

    fn on_mouse_move(&mut self, hwnd: HWND, x: f32, y: f32) {
        if let Some((p0, w0, moved)) = &mut self.drag {
            let mut pt = POINT::default();
            unsafe { let _ = GetCursorPos(&mut pt); }
            let (dx, dy) = (pt.x - p0.x, pt.y - p0.y);
            if *moved || dx.abs() + dy.abs() > 3 {
                *moved = true;
                unsafe { let _ = SetWindowPos(hwnd, None, w0.x + dx, w0.y + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); }
                self.hide_detail();
            }
            return;
        }
        if !self.hover {
            self.hover = true;
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            unsafe { let _ = TrackMouseEvent(&mut t); }
            self.repaint_hover();
        }
        let seg = match self.built.as_ref().map(|b| b.hit(x, y)) { Some(Hit::Seg(i)) => Some(i), _ => None };
        if seg != self.seg {
            match seg { Some(i) => self.show_detail(i), None => self.hide_detail() }
        }
    }

    fn toggle_view(&mut self) {
        self.settings.view = if self.settings.view == View::List { View::Line } else { View::List };
        self.settings.save();
        self.hide_detail();
        self.relayout();
    }

    fn toggle_lock(&mut self) {
        self.settings.locked ^= true;
        self.settings.save();
        self.hide_detail();
        set_locked(self.main, self.settings.locked);
    }

    fn apply_capture(&self) {
        let a = if self.settings.capture_hidden { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        unsafe {
            let _ = SetWindowDisplayAffinity(self.main, a);
            let _ = SetWindowDisplayAffinity(self.detail, a);
        }
    }

    fn toggle_visible(&mut self) {
        unsafe {
            let w = self.content();
            let show = !IsWindowVisible(w).as_bool();
            let _ = ShowWindow(w, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
            let _ = KillTimer(Some(w), T_ANIM); // a hidden window gets no WM_PAINT to stop it
        }
        self.hide_detail();
        self.update_pc_timer();
        self.relayout();
    }

    fn on_click(&mut self, x: f32, y: f32) {
        match self.built.as_ref().map_or(Hit::None, |b| b.hit(x, y)) {
            Hit::Refresh => self.shared.refresh(),
            Hit::Toggle if self.bar.is_none() => self.toggle_view(),
            Hit::Seg(i) | Hit::Agent(i) => {
                if let Some(p) = self.vis.get(i) {
                    open_app(self.main, p.id);
                }
                self.hide_detail();
            }
            _ => {}
        }
    }
}

/// Layered child of the taskbar, created from our thread (cross-process parent). Needs the app manifest's
/// Windows 8+ compatibility, else layered child windows are refused.
fn create_bar() -> Option<HWND> {
    unsafe {
        let tb = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
        let hinst = GetModuleHandleW(None).ok()?;
        CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("ai-usage"), w!("AI usage"), WS_CHILD | WS_VISIBLE,
            0, 0, 1, 1, Some(tb), None, Some(hinst.into()), None).ok()
    }
}

/// Primary taskbar's screen rect, the tray's left edge and the task buttons' (left, right) edges; the left
/// edge is the Start button's, which Windows 11 keeps as a hidden window where its XAML button is drawn.
fn taskbar_layout() -> Option<(RECT, i32, (i32, i32))> {
    unsafe {
        let tb = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
        let tray = FindWindowExW(Some(tb), None, w!("TrayNotifyWnd"), None).ok()?;
        let r = window_rect(tb);
        let tasks = FindWindowExW(Some(tb), None, w!("MSTaskSwWClass"), None).ok().map(window_rect);
        let start = FindWindowExW(Some(tb), None, w!("Start"), None).ok().map(|h| window_rect(h).left);
        let left = start.or(tasks.map(|t| t.left)).unwrap_or(r.left);
        Some((r, window_rect(tray).left, (left, tasks.map_or(r.left, |t| t.right))))
    }
}

/// Opens settings.json with its associated app, or Notepad when .json has none. Read at start only.
fn open_settings(s: &Settings) {
    let p = state::app_dir().join("settings.json");
    if !p.exists() {
        s.save();
    }
    let p = HSTRING::from(p.as_os_str());
    unsafe {
        // the app registered for .json, started directly: ShellExecute on the file shows the "open with" picker
        // when the user never picked a default, even with an editor registered. None found → Notepad.
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = AssocQueryStringW(ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_EXECUTABLE, w!(".json"), w!("open"), Some(PWSTR(buf.as_mut_ptr())), &mut n).is_ok();
        let quoted = HSTRING::from(format!("\"{p}\""));
        if !ok || ShellExecuteW(None, w!("open"), PCWSTR(buf.as_ptr()), &quoted, None, SW_SHOWNORMAL).0 as isize <= 32 {
            ShellExecuteW(None, w!("open"), w!("notepad.exe"), &quoted, None, SW_SHOWNORMAL);
        }
    }
}

/// Opens an agent's desktop app like its Start menu entry does (a running one comes to the front); a tray
/// message if it isn't installed. By app ID, not URL scheme: an unknown scheme pops up a Windows dialog.
fn open_app(hwnd: HWND, id: &'static str) {
    let apps: &[&str] = match id {
        "claude" => &["Claude_pzs8sxrjxfjjc!Claude", "com.squirrel.AnthropicClaude.claude"], // Store package, older installer
        "codex" => &["OpenAI.Codex_2p2nqsd0c76g0!App"],
        _ => &["electron.app.Antigravity"],
    };
    let hwnd = hwnd.0 as isize;
    // off the UI thread: in the taskbar we share Explorer's input queue, and the shell call may wait on Explorer
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let opened = apps.iter().any(|a| {
            let file = HSTRING::from(format!("shell:AppsFolder\\{a}"));
            let mut i = SHELLEXECUTEINFOW { cbSize: size_of::<SHELLEXECUTEINFOW>() as u32, fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC, lpFile: PCWSTR(file.as_ptr()), nShow: SW_SHOWNORMAL.0, ..Default::default() };
            ShellExecuteExW(&mut i).is_ok()
        });
        if !opened {
            notify(HWND(hwnd as _), &tf(T::AppMissing, fmt::name(id, false)));
        }
        CoUninitialize();
    });
}

/// Light taskbar: the bar gets a dark backing so its light text stays readable.
fn light_taskbar() -> bool {
    let (mut v, mut len) = (0u32, 4u32);
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("SystemUsesLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as _), Some(&mut len)) }.is_ok() && v == 1
}

fn client_dip(hwnd: HWND, lp: LPARAM) -> (f32, f32) {
    let s = scale(hwnd);
    ((lp.0 & 0xffff) as i16 as f32 / s, ((lp.0 >> 16) & 0xffff) as i16 as f32 / s)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                with_app(|a| a.paint(hwnd));
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                with_app(|a| if hwnd == a.main { a.relayout() });
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            // DWM draws system backdrops only on active frames; claim "active" forever so Acrylic stays on.
            WM_NCACTIVATE => DefWindowProcW(hwnd, msg, WPARAM(1), lp),
            // wp: 0 daily check staged an update, 1 menu check staged one, 2 menu check: latest, 3 menu check failed
            WM_APP_UPDATE if wp.0 >= 2 => {
                notify(hwnd, t(if wp.0 == 2 { T::UpToDate } else { T::UpdateFailed }));
                LRESULT(0)
            }
            WM_APP_UPDATE => {
                // swap in the staged exe and start it; it waits for this copy's single-instance mutex to go
                if (wp.0 == 1 || update::ENABLED.load(Ordering::Relaxed))
                    && let Some(exe) = update::swap()
                    && std::process::Command::new(exe).arg("--after-update").spawn().is_ok()
                {
                    exit_log("exit: restarting into the update");
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_CLOSE if is_main(hwnd) => {
                exit_log("exit: WM_CLOSE from another program");
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_ENDSESSION if wp.0 != 0 && is_main(hwnd) => {
                // the process is ended right after this returns; lParam bit 0 = ENDSESSION_CLOSEAPP (Restart Manager)
                exit_log(if lp.0 & 1 != 0 { "exit: closed by Restart Manager (an installer or updater)" } else { "exit: Windows shutdown / sign-out" });
                LRESULT(0)
            }
            WM_APP_PAINT => {
                with_app(|a| a.paint(hwnd));
                LRESULT(0)
            }
            WM_APP_DATA => {
                with_app(App::relayout);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = client_dip(hwnd, lp);
                with_app(|a| if hwnd == a.content() { a.on_mouse_move(hwnd, x, y) });
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with_app(|a| {
                    a.hover = false;
                    a.hide_detail();
                    a.repaint_hover();
                });
                LRESULT(0)
            }
            // hand over anything clickable (agents, buttons), else the class arrow
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
                let s = scale(hwnd);
                let hand = with_app(|a| hwnd == a.content() && a.built.as_ref().is_some_and(|b| b.hit(pt.x as f32 / s, pt.y as f32 / s) != Hit::None)).unwrap_or(false);
                if !hand {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                SetCursor(LoadCursorW(None, IDC_HAND).ok());
                LRESULT(1)
            }
            WM_LBUTTONDOWN => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let r = window_rect(hwnd);
                if with_app(|a| a.bar != Some(hwnd)).unwrap_or(false) { // the bar stays put in the taskbar
                    with_app(|a| a.drag = Some((pt, POINT { x: r.left, y: r.top }, false)));
                    SetCapture(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = client_dip(hwnd, lp);
                let moved = with_app(|a| a.drag.take().is_some_and(|d| d.2)).unwrap_or(false);
                let _ = ReleaseCapture();
                with_app(|a| {
                    if moved {
                        let r = window_rect(hwnd);
                        a.settings.pos = Some((r.left, r.top));
                        a.settings.save();
                    } else {
                        a.on_click(x, y);
                    }
                });
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                with_app(|a| a.drag = None);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                with_app(|a| a.menu(a.main)); // not the bar: SetForegroundWindow on Explorer's child is unreliable
                LRESULT(0)
            }
            WM_TIMER => {
                with_app(|a| match wp.0 {
                    T_MINUTE => {
                        let _ = SetWindowPos(a.main, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                        a.relayout();
                    }
                    T_PC => a.sample_pc(),
                    T_BAR => a.place_bar(None),
                    _ => a.invalidate(),
                });
                LRESULT(0)
            }
            WM_HOTKEY if wp.0 == HOTKEY_LOCK as usize => {
                with_app(App::toggle_lock);
                LRESULT(0)
            }
            WM_TRAY => {
                match lp.0 as u32 & 0xffff {
                    WM_RBUTTONUP => { with_app(|a| a.menu(a.main)); }
                    WM_LBUTTONUP => { with_app(App::toggle_visible); }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_APP_SHOW => {
                with_app(|a| if !IsWindowVisible(a.content()).as_bool() { a.toggle_visible() });
                LRESULT(0)
            }
            // Broadcasts reach both windows; act once, from main, without the App borrow (may be inside the menu loop).
            WM_POWERBROADCAST if wp.0 as u32 == PBT_APMRESUMEAUTOMATIC && is_main(hwnd) => {
                if let Some(s) = SHARED.get() { s.resume() }
                LRESULT(1)
            }
            // Installers broadcast "Environment" after changing PATH; rescan so new CLIs show up.
            WM_SETTINGCHANGE if is_main(hwnd) && lp.0 != 0 && PCWSTR(lp.0 as _).to_string().is_ok_and(|s| s == "Environment") => {
                if let Some(s) = SHARED.get() { s.rescan() }
                LRESULT(0)
            }
            // Light/dark theme switch: swap the tray icon colour and the bar's backing.
            WM_SETTINGCHANGE if is_main(hwnd) && lp.0 != 0 && PCWSTR(lp.0 as _).to_string().is_ok_and(|s| s == "ImmersiveColorSet") => {
                with_app(|a| a.relayout());
                LRESULT(0)
            }
            m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) && is_main(hwnd) => {
                tray(hwnd, NIM_ADD, t(T::AppName));
                with_app(|a| if a.settings.taskbar { a.set_taskbar(true) } else { a.relayout() }); // new Explorer: new taskbar to live in
                LRESULT(0)
            }
            WM_DESTROY if !is_main(hwnd) => LRESULT(0), // the bar dies with Explorer; TaskbarCreated rebuilds it
            WM_DESTROY => {
                exit_log("exit: window destroyed (no known reason)");
                tray(hwnd, NIM_DELETE, "");
                with_app(|a| a.shared.quit());
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

static EXIT_LOGGED: AtomicBool = AtomicBool::new(false);

/// The first known reason wins; WM_DESTROY's catch-all then adds nothing.
fn exit_log(why: &str) {
    if !EXIT_LOGGED.swap(true, Ordering::Relaxed) {
        state::log_event(why);
    }
}

fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // single instance: wake the running copy and leave (its handle lives until process exit)
        // started by the updater: the old copy is still exiting, so wait (≤ 10 s) for its mutex instead of leaving
        let after_update = std::env::args().any(|a| a == "--after-update");
        let mut waits = 0;
        let _mutex = loop {
            let m = CreateMutexW(None, false, w!("Local\\ai-usage"))?;
            if GetLastError() != ERROR_ALREADY_EXISTS {
                break m;
            }
            if after_update && waits < 50 {
                let _ = CloseHandle(m);
                waits += 1;
                std::thread::sleep(std::time::Duration::from_millis(200));
                continue;
            }
            if after_update {
                state::log_event("start after update gave up: the old copy is still running");
            }
            if let Ok(h) = FindWindowW(w!("ai-usage"), None) {
                let _ = PostMessageW(Some(h), WM_APP_SHOW, WPARAM(0), LPARAM(0));
            }
            return Ok(());
        };
        state::log_event(if after_update { "start (after update)" } else { "start" });
        update::cleanup();
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: w!("ai-usage"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let settings = Settings::load();
        i18n::set(settings.lang.as_deref().and_then(Lang::from_code).unwrap_or_else(Lang::system));
        let shared = Shared::new(settings.show);
        let main = create_window(WINDOW_EX_STYLE(0))?;
        let detail = create_window(WINDOW_EX_STYLE(0))?;
        // saved position if it still lands on a monitor, else top-right of the primary work area
        let on_screen = |&(x, y): &(i32, i32)| !MonitorFromRect(&RECT { left: x, top: y, right: x + 40, bottom: y + 40 }, MONITOR_DEFAULTTONULL).is_invalid();
        let mut settings = settings;
        settings.pos = settings.pos.filter(on_screen); // off-screen → None → relayout anchors top-right of the primary monitor
        let (x, y) = settings.pos.unwrap_or((0, 0)); // (0, 0): primary monitor, for the top-right anchor
        let _ = SetWindowPos(main, None, x, y, 1, 1, SWP_NOZORDER | SWP_NOACTIVATE);
        let (locked, in_taskbar) = (settings.locked, settings.taskbar);
        update::ENABLED.store(settings.auto_update, Ordering::Relaxed);
        APP.with(|a| -> Result<()> {
            *a.borrow_mut() = Some(App {
                gfx: Gfx::new()?, main, detail, surf: Surface::default(), surf_detail: Surface::default(), bar: None, surf_bar: ui::Layered::default(), anim: Anim::default(),
                shared: shared.clone(), settings: settings.clone(), vis: Vec::new(), note: None, built: None, hover: false, seg: None,
                drag: None, cpu_prev: None, gpu: None, net_prev: None, pc: Pc::default(),
            });
            Ok(())
        })?;
        let hmain = main.0 as isize;
        MAIN.store(hmain, Ordering::Relaxed);
        let _ = SHARED.set(shared.clone());
        state::start(shared, settings, move || {
            let _ = PostMessageW(Some(HWND(hmain as _)), WM_APP_DATA, WPARAM(0), LPARAM(0));
        });
        update::start(move || {
            let _ = PostMessageW(Some(HWND(hmain as _)), WM_APP_UPDATE, WPARAM(0), LPARAM(0));
        });
        tray(main, NIM_ADD, t(T::AppName));
        let _ = RegisterHotKey(Some(main), HOTKEY_LOCK, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, u32::from(b'U'));
        if !in_taskbar {
            let _ = ShowWindow(main, SW_SHOWNOACTIVATE);
        }
        if locked {
            set_locked(main, true);
        }
        SetTimer(Some(main), T_MINUTE, 60_000, None);
        with_app(|a| {
            a.gfx.used = a.settings.show_used;
            a.gfx.lowest = a.settings.lowest_only;
            a.apply_capture();
            if a.settings.taskbar { a.set_taskbar(true) } // falls back to floating if the taskbar can't host it
            a.update_pc_timer();
            a.relayout();
        });
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

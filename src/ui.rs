//! Direct2D/DirectWrite drawing. Layout is built once as a list of primitives, so measuring and painting share it.
use crate::fmt::{self, Tone};
use crate::i18n::{self, T, tf};
use crate::model::{ProviderUsage, Status, UsageWindow};
use crate::state::View;
use crate::sys;
use std::collections::HashMap;
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, UpdateLayeredWindow, ULW_ALPHA};
use windows::core::*;
use windows_numerics::Vector2;

const ICONS: &[u8; 12288] = include_bytes!("../assets/icons.bgra");

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}
const fn ink(a: f32) -> D2D1_COLOR_F { rgba(0xed, 0xed, 0xed, a) }
const TEXT1: D2D1_COLOR_F = ink(1.0);
const TEXT2: D2D1_COLOR_F = rgba(0xa1, 0xa1, 0xa6, 1.0);
const TEXT3: D2D1_COLOR_F = rgba(0x85, 0x85, 0x8b, 1.0);
const WARN: D2D1_COLOR_F = rgba(0xf0, 0xa2, 0x4b, 1.0);
const CRIT: D2D1_COLOR_F = rgba(0xe5, 0x48, 0x4d, 1.0);
pub const TINT_MAIN: f32 = 0.62;
pub const TINT_DETAIL: f32 = 0.72;

const W: f32 = 344.0; // list / detail width
const ICON_REFRESH: &str = "\u{E72C}";
const ICON_LINE: &str = "\u{E72A}"; // list → one line
const ICON_LIST: &str = "\u{E8FD}"; // one line → list

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit { None, Refresh, Toggle, Seg(usize), Agent(usize) } // Seg: one-line view (hover shows details), Agent: list section

/// PC usage shown in the PC section; `None` fields are turned off.
#[derive(Clone, Copy, PartialEq, Default)]
pub struct Pc { pub cpu: Option<Option<f32>>, pub mem: Option<(u64, u64)>, pub gpu: Option<Option<f32>>, pub vram: Option<(u64, u64)>, pub net: Option<Option<(f64, f64)>> } // Some(None) = first sample pending; net = bytes/s down, up

pub enum Kind<'a> {
    Main { view: View, ps: &'a [ProviderUsage], pc: Option<Pc>, note: Option<&'static str> },
    Detail(&'a ProviderUsage),
}

#[derive(Clone, Copy, PartialEq)]
enum Font { Small, Body, Strong, Glyph }

enum Prim {
    Fill(D2D_RECT_F, D2D1_COLOR_F, f32),
    Text(f32, f32, IDWriteTextLayout, D2D1_COLOR_F),
    Icon(usize, f32, f32),
}

/// Result of a layout pass: DIP size, hit areas, primitives, and whether an animation is still running.
pub struct Built { pub size: (f32, f32), hits: Vec<(D2D_RECT_F, Hit)>, prims: Vec<Prim>, pub moving: bool }

impl Built {
    pub fn hit(&self, x: f32, y: f32) -> Hit {
        self.hits.iter().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map_or(Hit::None, |h| h.1)
    }
    pub fn rect(&self, h: Hit) -> Option<D2D_RECT_F> {
        self.hits.iter().find(|x| x.1 == h).map(|x| x.0)
    }
}

/// Tweens keyed by element; `get` returns the current value and restarts when the target changes.
#[derive(Default)]
pub struct Anim { map: HashMap<String, (f32, f32, Instant, f32)>, moving: bool }

impl Anim {
    fn get(&mut self, key: &str, to: f32, ms: f32) -> f32 {
        let now = Instant::now();
        let at = |e: &(f32, f32, Instant, f32)| {
            let p = (now.duration_since(e.2).as_secs_f32() * 1000.0 / e.3).min(1.0);
            (e.0 + (e.1 - e.0) * fmt::ease(p), p < 1.0)
        };
        let e = self.map.entry(key.to_string()).or_insert((to, to, now, ms));
        if e.1 != to {
            *e = (at(e).0, to, now, ms);
        }
        let (v, running) = at(e);
        self.moving |= running;
        v
    }
}

/// Device-independent resources shared by every window.
pub struct Gfx {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    typo: IDWriteTypography,
    fonts: [IDWriteTextFormat; 4],
    pct_w: f32, // width of "100%" at 13 DIP, reserved in the one-line view
    rate_w: f32, // width of "999K", the widest network rate
    pub used: bool, // show % used instead of % remaining (Settings::show_used)
    pub lowest: bool, // line view: one gauge per agent (Settings::lowest_only)
    pub compact: bool, // taskbar: no agent names, no window labels, tighter padding, no toggle button
    cpu_name: String,
    pub gpu_name: String,
    fam: [HSTRING; 2], // text, icon glyphs
}

/// Per-window render target; recreated on D2DERR_RECREATE_TARGET.
#[derive(Default)]
pub struct Surface {
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    icons: Option<ID2D1Bitmap>,
}

fn rect(l: f32, t: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: l + w, bottom: t + h }
}

fn lerp(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: a.a + (b.a - a.a) * t }
}

/// Tone as 0 / 1 / 2 so colours can be tweened.
fn tone_f(t: Tone) -> f32 {
    match t { Tone::Normal => 0.0, Tone::Warn => 1.0, Tone::Crit => 2.0 }
}
fn tone_color(base: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    if t <= 1.0 { lerp(base, WARN, t) } else { lerp(WARN, CRIT, t - 1.0) }
}

/// Down and up rate as shown ("80K"), or dashes while the first sample is pending.
fn rates(net: Option<(f64, f64)>) -> [String; 2] {
    net.map_or(["–".into(), "–".into()], |(d, u)| [sys::fmt_rate(d), sys::fmt_rate(u)])
}

fn icon_index(id: &str) -> usize {
    match id { "claude" => 0, "codex" => 1, _ => 2 }
}

fn make_fonts(dw: &IDWriteFactory, [text, glyph]: &[HSTRING; 2]) -> Result<[IDWriteTextFormat; 4]> {
    let loc = HSTRING::from(i18n::get().locale());
    let fmt = |fam: &HSTRING, w: i32, size: f32| unsafe { dw.CreateTextFormat(fam, None, DWRITE_FONT_WEIGHT(w), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, &loc) };
    Ok([fmt(text, 400, 12.0)?, fmt(text, 400, 13.0)?, fmt(text, 500, 13.0)?, fmt(glyph, 400, 14.0)?])
}

impl Gfx {
    pub fn new() -> Result<Gfx> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let typo = dw.CreateTypography()?;
            typo.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, parameter: 1 })?;
            let mut coll = None;
            dw.GetSystemFontCollection(&mut coll, false)?;
            let has = |name: &HSTRING| {
                let (mut i, mut found) = (0u32, BOOL(0));
                coll.as_ref().is_some_and(|c| c.FindFamilyName(name, &mut i, &mut found).is_ok() && found.as_bool())
            };
            let pick = |a: &str, b: &str| { let a = HSTRING::from(a); if has(&a) { a } else { HSTRING::from(b) } };
            let fam = [pick("Segoe UI Variable Text", "Segoe UI"), pick("Segoe Fluent Icons", "Segoe MDL2 Assets")];
            let fonts = make_fonts(&dw, &fam)?;
            let mut g = Gfx { d2d, dw, typo, fonts, fam, pct_w: 0.0, rate_w: 0.0, used: false, lowest: false, compact: false, cpu_name: sys::cpu_name(), gpu_name: String::new() };
            g.pct_w = g.text("100%", Font::Body, None, 20.0)?.1.ceil();
            g.rate_w = g.text("999K", Font::Body, None, 20.0)?.1.ceil();
            Ok(g)
        }
    }

    /// Language changed: text formats carry the locale DirectWrite uses to pick CJK glyphs.
    pub fn relocale(&mut self) -> Result<()> {
        self.fonts = make_fonts(&self.dw, &self.fam)?;
        Ok(())
    }

    /// Layout of one string: vertically centred in `h`, right-aligned when `w` is given. Returns (layout, width).
    fn text(&self, s: &str, f: Font, w: Option<f32>, h: f32) -> Result<(IDWriteTextLayout, f32)> {
        unsafe {
            let wide: Vec<u16> = s.encode_utf16().collect();
            let l = self.dw.CreateTextLayout(&wide, &self.fonts[f as usize], w.unwrap_or(4096.0), h)?;
            l.SetTypography(&self.typo, DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 })?;
            l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            l.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            if w.is_some() {
                l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            l.GetMetrics(&mut m)?;
            Ok((l, m.widthIncludingTrailingWhitespace))
        }
    }

    /// Lay out a window's content. `anim = None` measures without animation (targets only).
    pub fn build(&self, kind: &Kind, now: i64, hover: bool, anim: Option<&mut Anim>) -> Result<Built> {
        let mut fallback = Anim::default();
        let anim = anim.unwrap_or(&mut fallback);
        anim.moving = false;
        let mut b = Built { size: (0.0, 0.0), hits: Vec::new(), prims: Vec::new(), moving: false };
        match kind {
            Kind::Main { view: View::List, ps, pc, note } => self.list(&mut b, anim, ps, *pc, *note, now, hover)?,
            Kind::Main { view: View::Line, ps, pc, note } => self.line(&mut b, anim, ps, *pc, *note, now, hover)?,
            Kind::Detail(p) => {
                let mut y = self.section(&mut b, anim, p, now, 12.0)?;
                if let Some(t) = p.fetched_at {
                    y += 8.0;
                    let (l, _) = self.text(&tf(T::Updated, fmt::ago(t, now)), Font::Small, None, 20.0)?;
                    b.prims.push(Prim::Text(16.0, y, l, TEXT3));
                    y += 20.0;
                }
                b.size = (W, y + 12.0);
            }
        }
        b.moving = anim.moving;
        Ok(b)
    }

    fn divider_h(b: &mut Built, y: f32) {
        b.prims.push(Prim::Fill(rect(16.0, y, W - 32.0, 1.0), ink(0.08), 0.0));
    }

    /// Bar of `bw` at (x, row y); value animated under `key`. `pace` draws the tick; `idle` = not started.
    #[allow(clippy::too_many_arguments)]
    fn bar(&self, b: &mut Built, anim: &mut Anim, key: &str, x: f32, y: f32, bw: f32, value: f32, tone: f32, pace: Option<f32>, idle: bool, snap: bool) {
        let v = if snap { value } else { anim.get(key, value, 400.0) };
        let by = y - 2.0;
        b.prims.push(Prim::Fill(rect(x, by, bw, 4.0), ink(0.12), 2.0));
        let fill = if idle { ink(0.28) } else { tone_color(ink(0.86), tone) };
        let fw = bw * v.clamp(0.0, 100.0) / 100.0;
        if fw > 0.0 {
            b.prims.push(Prim::Fill(rect(x, by, fw.max(4.0).min(bw), 4.0), fill, 2.0));
        }
        if let Some(p) = pace {
            b.prims.push(Prim::Fill(rect((x + bw * p - 0.5).min(x + bw - 1.0), by - 2.0, 1.0, 8.0), ink(0.55), 0.0));
        }
    }

    /// One agent section of the list (and detail) view; returns the y below it.
    fn section(&self, b: &mut Built, anim: &mut Anim, p: &ProviderUsage, now: i64, mut y: f32) -> Result<f32> {
        b.prims.push(Prim::Icon(icon_index(p.id), 16.0, y + 2.0));
        let (l, mut x) = self.text(fmt::name(p.id, false), Font::Strong, None, 20.0)?;
        b.prims.push(Prim::Text(40.0, y, l, TEXT1));
        x += 40.0 + 8.0;
        let failed = p.status != Status::Ok && !p.windows.is_empty();
        let stale = p.fetched_at.filter(|_| failed).map(|t| tf(T::Stale, fmt::ago(t, now)));
        for s in p.plan.iter().chain(stale.iter()) {
            let (l, w) = self.text(s, Font::Small, None, 20.0)?;
            b.prims.push(Prim::Text(x, y, l, TEXT3));
            x += w + 8.0;
        }
        y += 20.0;
        if p.windows.is_empty() {
            let msg = fmt::err_text(p.status, false).unwrap_or(i18n::t(T::Loading));
            let (l, _) = self.text(msg, Font::Small, None, 48.0)?;
            b.prims.push(Prim::Text(40.0, y, l, TEXT2));
            return Ok(y + 48.0);
        }
        for (i, w) in p.windows.iter().enumerate() {
            self.row(b, anim, &format!("{}/{i}", p.id), y, &fmt::label(w), w, now)?;
            y += 24.0;
        }
        // old values kept after a failed fetch: say why, or "N hours ago" alone looks like a freeze
        if let Some(msg) = fmt::err_text(p.status, false).filter(|_| failed) {
            let (l, _) = self.text(msg, Font::Small, Some(288.0), 20.0)?;
            b.prims.push(Prim::Text(40.0, y + 4.0, l, TEXT2));
            y += 24.0;
        }
        Ok(y)
    }

    #[allow(clippy::too_many_arguments)]
    fn row_cells(&self, b: &mut Built, anim: &mut Anim, key: &str, y: f32, label: &str, value: f32, tone: Tone, right: Option<&str>, pace: Option<f32>, idle: bool, snap: bool) -> Result<()> {
        let mid = y + 12.0;
        let (l, _) = self.text(label, Font::Small, None, 24.0)?;
        b.prims.push(Prim::Text(40.0, y, l, TEXT2));
        let t = anim.get(&format!("{key}/c"), tone_f(tone), 160.0);
        self.bar(b, anim, key, 136.0, mid, 72.0, value, t, pace, idle, snap);
        let pct = if value.is_nan() { "–".to_string() } else { format!("{}%", value.round()) };
        let (l, _) = self.text(&pct, Font::Body, Some(40.0), 24.0)?;
        b.prims.push(Prim::Text(220.0, y, l, if idle { TEXT2 } else { tone_color(TEXT1, t) }));
        if let Some(r) = right {
            let (l, _) = self.text(r, Font::Small, Some(56.0), 24.0)?;
            b.prims.push(Prim::Text(272.0, y, l, TEXT3));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn row(&self, b: &mut Built, anim: &mut Anim, key: &str, y: f32, label: &str, w: &UsageWindow, now: i64) -> Result<()> {
        let idle = w.resets_at.is_none();
        let reset = fmt::fmt_reset(w.resets_at, now);
        let (v, pace) = fmt::shown(w, self.used, now);
        self.row_cells(b, anim, key, y, label, v, fmt::tone(w.remaining), Some(&reset), pace, idle, false)
    }

    fn button(&self, b: &mut Built, x: f32, y: f32, glyph: &str, hit: Hit, alpha: f32) -> Result<()> {
        b.hits.push((rect(x, y, 28.0, 28.0), hit));
        if alpha > 0.0 {
            let (l, w) = self.text(glyph, Font::Glyph, None, 28.0)?;
            b.prims.push(Prim::Text(x + (28.0 - w) / 2.0, y, l, lerp(ink(0.0), TEXT2, alpha)));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn list(&self, b: &mut Built, anim: &mut Anim, ps: &[ProviderUsage], pc: Option<Pc>, note: Option<&str>, now: i64, hover: bool) -> Result<()> {
        let mut y = 12.0;
        if let Some(n) = note {
            let (l, _) = self.text(n, Font::Small, None, 48.0)?;
            b.prims.push(Prim::Text(16.0, y, l, TEXT2));
            y += 48.0;
        }
        for (i, p) in ps.iter().enumerate() {
            if i > 0 {
                Self::divider_h(b, y + 8.0);
                y += 17.0;
            }
            let top = y;
            y = self.section(b, anim, p, now, y)?;
            b.hits.push((rect(0.0, top, W, y - top), Hit::Agent(i)));
        }
        if let Some(pc) = pc {
            if !ps.is_empty() || note.is_some() {
                Self::divider_h(b, y + 8.0);
                y += 17.0;
            }
            let (l, _) = self.text("PC", Font::Strong, None, 20.0)?;
            b.prims.push(Prim::Text(40.0, y, l, TEXT1));
            y += 20.0;
            if let Some(cpu) = pc.cpu {
                let v = cpu.unwrap_or(f32::NAN);
                self.row_cells(b, anim, "cpu", y, "CPU", v, fmt::used_tone(v), Some(&self.cpu_name).filter(|n| !n.is_empty()).map(|n| n.as_str()), None, false, true)?;
                y += 24.0;
            }
            if let Some((used, total)) = pc.mem {
                let v = used as f32 * 100.0 / total.max(1) as f32;
                self.row_cells(b, anim, "mem", y, i18n::t(T::Memory), v, fmt::used_tone(v), Some(&sys::fmt_mem(used, total)), None, false, true)?;
                y += 24.0;
            }
            if let Some(gpu) = pc.gpu {
                let v = gpu.unwrap_or(f32::NAN);
                self.row_cells(b, anim, "gpu", y, "GPU", v, fmt::used_tone(v), Some(&self.gpu_name).filter(|n| !n.is_empty()).map(|n| n.as_str()), None, false, true)?;
                y += 24.0;
            }
            if let Some((used, total)) = pc.vram {
                let v = used as f32 * 100.0 / total.max(1) as f32;
                self.row_cells(b, anim, "vram", y, "VRAM", v, fmt::used_tone(v), Some(&sys::fmt_mem(used, total)), None, false, true)?;
                y += 24.0;
            }
            if let Some(net) = pc.net {
                let (l, _) = self.text(i18n::t(T::Network), Font::Small, None, 24.0)?;
                b.prims.push(Prim::Text(40.0, y, l, TEXT2));
                // down in the gauge column, up in the % column: both start at a fixed x, so nothing shifts
                for ((arrow, s), x) in ["↓", "↑"].into_iter().zip(rates(net)).zip([136.0, 220.0]) {
                    let (l, w) = self.text(arrow, Font::Small, None, 24.0)?;
                    b.prims.push(Prim::Text(x, y, l, TEXT3));
                    let s = if s == "–" { s } else { format!("{s}B/s") };
                    b.prims.push(Prim::Text(x + w + 4.0, y, self.text(&s, Font::Body, None, 24.0)?.0, TEXT1));
                }
                y += 24.0;
            }
        }
        // footer: "updated n minutes ago" + refresh / toggle buttons (visible on hover)
        Self::divider_h(b, y + 8.0);
        y += 9.0;
        if let Some(t) = ps.iter().filter_map(|p| p.fetched_at).max() {
            let (l, _) = self.text(&tf(T::Updated, fmt::ago(t, now)), Font::Small, None, 36.0)?;
            b.prims.push(Prim::Text(16.0, y, l, TEXT3));
        }
        let a = anim.get("btn", if hover { 1.0 } else { 0.0 }, 160.0);
        self.button(b, W - 16.0 - 28.0 - 4.0 - 28.0, y + 4.0, ICON_REFRESH, Hit::Refresh, a)?;
        self.button(b, W - 16.0 - 28.0, y + 4.0, ICON_LINE, Hit::Toggle, a)?;
        b.size = (W, y + 36.0 + 4.0);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn line(&self, b: &mut Built, anim: &mut Anim, ps: &[ProviderUsage], pc: Option<Pc>, note: Option<&str>, now: i64, hover: bool) -> Result<()> {
        const H: f32 = 36.0;
        let pad = if self.compact { 6.0 } else { 12.0 };
        let mut x = pad;
        let mut first = note.is_none();
        let sep = |b: &mut Built, x: &mut f32, first: &mut bool| {
            if !std::mem::take(first) {
                *x += pad;
                b.prims.push(Prim::Fill(rect(*x, 8.0, 1.0, 20.0), ink(0.08), 0.0));
                *x += pad + 1.0;
            }
        };
        let gap = if self.compact { 4.0 } else { 8.0 };
        // % right-aligned in a fixed "100%" box, so nothing shifts as digits come and go
        let pct = |s: &str| -> Result<IDWriteTextLayout> { Ok(self.text(s, Font::Body, Some(self.pct_w), H)?.0) };
        let put = |b: &mut Built, x: &mut f32, s: &str, f: Font, c: D2D1_COLOR_F| -> Result<()> {
            let (l, w) = self.text(s, f, None, H)?;
            b.prims.push(Prim::Text(*x, 0.0, l, c));
            *x += w;
            Ok(())
        };
        if let Some(n) = note {
            put(b, &mut x, n, Font::Small, TEXT2)?;
        }
        for (i, p) in ps.iter().enumerate() {
            sep(b, &mut x, &mut first);
            let start = x;
            b.prims.push(Prim::Icon(icon_index(p.id), x, 10.0));
            if self.compact {
                x += 22.0;
            } else {
                x += 24.0;
                put(b, &mut x, fmt::name(p.id, true), Font::Small, TEXT2)?;
                x += 8.0;
            }
            let ws = fmt::line_windows(p, self.lowest);
            let failed = p.status != Status::Ok; // old values: drawn muted
            if ws.is_empty() {
                put(b, &mut x, fmt::err_text(p.status, true).unwrap_or("…"), Font::Small, TEXT2)?;
            } else {
                // 5h on top, weekly below; a single window sits in the middle
                for (k, w) in ws.iter().enumerate() {
                    let cy = if ws.len() == 1 { H / 2.0 } else { [11.0, 25.0][k] };
                    let t = anim.get(&format!("{}/l{k}/c", p.id), tone_f(fmt::tone(w.remaining)), 160.0);
                    let (v, pace) = fmt::shown(w, self.used, now);
                    self.bar(b, anim, &format!("{}/l{k}", p.id), x, cy, 36.0, v, t, pace, failed || w.resets_at.is_none(), false);
                    let s = format!("{}%", v.round());
                    let l = if ws.len() == 1 { pct(&s)? } else { self.text(&s, Font::Small, Some(self.pct_w), 14.0)?.0 };
                    let ty = if ws.len() == 1 { 0.0 } else { cy - 7.0 };
                    b.prims.push(Prim::Text(x + 36.0 + gap, ty, l, if failed { TEXT3 } else { tone_color(TEXT1, t) }));
                }
                x += 36.0 + gap + self.pct_w;
            }
            b.hits.push((rect(start - pad, 0.0, x - start + 2.0 * pad, H), Hit::Seg(i)));
        }
        if let Some(pc) = pc.filter(|pc| pc.cpu.is_some() || pc.mem.is_some() || pc.gpu.is_some() || pc.vram.is_some() || pc.net.is_some()) {
            sep(b, &mut x, &mut first);
            let share = |m: Option<(u64, u64)>| m.map(|(u, t)| u as f32 * 100.0 / t.max(1) as f32);
            let (mem, vram) = (share(pc.mem), share(pc.vram));
            let rows: Vec<_> = [("CPU", pc.cpu.map(|c| c.unwrap_or(f32::NAN))), ("MEM", mem), ("GPU", pc.gpu.map(|c| c.unwrap_or(f32::NAN))), ("VRAM", vram)].into_iter().filter_map(|(n, v)| v.map(|v| (n, v))).collect();
            let txt = |v: f32| if v.is_nan() { "–".to_string() } else { format!("{}%", v.round()) };
            if self.compact {
                // taskbar: two per cell, one over the other (CPU over MEM, GPU over VRAM), labels in one column, % right-aligned
                for (c, cell) in rows.chunks(2).enumerate() {
                    if c > 0 {
                        x += 8.0;
                    }
                    let ls = cell.iter().map(|(n, _)| self.text(n, Font::Small, None, 14.0)).collect::<Result<Vec<_>>>()?;
                    let lw = ls.iter().fold(0.0f32, |m, l| m.max(l.1));
                    for (k, (&(name, v), (l, _))) in cell.iter().zip(ls).enumerate() {
                        let ty = if cell.len() == 1 { H / 2.0 - 7.0 } else { [4.0, 18.0][k] };
                        b.prims.push(Prim::Text(x, ty, l, TEXT3));
                        let t = anim.get(&format!("{name}/c"), tone_f(fmt::used_tone(v)), 160.0);
                        let pl = self.text(&txt(v), Font::Small, Some(self.pct_w), 14.0)?.0;
                        b.prims.push(Prim::Text(x + lw + gap, ty, pl, tone_color(TEXT1, t)));
                    }
                    x += lw + gap + self.pct_w;
                }
                // network: down over up, in its own cell
                if let Some(net) = pc.net {
                    if !rows.is_empty() {
                        x += 8.0;
                    }
                    let lw = self.text("↓", Font::Small, None, 14.0)?.1;
                    for ((arrow, s), ty) in ["↓", "↑"].into_iter().zip(rates(net)).zip([4.0, 18.0]) {
                        b.prims.push(Prim::Text(x, ty, self.text(arrow, Font::Small, None, 14.0)?.0, TEXT3));
                        b.prims.push(Prim::Text(x + lw + gap, ty, self.text(&s, Font::Small, Some(self.rate_w), 14.0)?.0, TEXT1));
                    }
                    x += lw + gap + self.rate_w;
                }
            } else {
                for (name, v) in rows {
                    put(b, &mut x, name, Font::Small, TEXT3)?;
                    x += gap;
                    let t = anim.get(&format!("{name}/c"), tone_f(fmt::used_tone(v)), 160.0);
                    b.prims.push(Prim::Text(x, 0.0, pct(&txt(v))?, tone_color(TEXT1, t)));
                    x += self.pct_w + 8.0;
                }
                if let Some(net) = pc.net {
                    put(b, &mut x, "NET", Font::Small, TEXT3)?;
                    for (arrow, s) in ["↓", "↑"].into_iter().zip(rates(net)) {
                        x += gap;
                        put(b, &mut x, arrow, Font::Small, TEXT3)?;
                        b.prims.push(Prim::Text(x, 0.0, self.text(&s, Font::Body, Some(self.rate_w), H)?.0, TEXT1));
                        x += self.rate_w;
                    }
                    x += 8.0;
                }
                x -= 8.0;
            }
        }
        x += pad;
        if self.compact {
            b.size = (x, H);
            return Ok(());
        }
        let a = anim.get("btn", if hover { 1.0 } else { 0.0 }, 160.0);
        self.button(b, x, 4.0, ICON_LIST, Hit::Toggle, a)?;
        b.size = (x + 28.0 + 4.0, H);
        Ok(())
    }

    fn target(&self, s: &mut Surface, hwnd: HWND) -> Result<ID2D1HwndRenderTarget> {
        if let Some(rt) = &s.rt {
            return Ok(rt.clone());
        }
        unsafe {
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc)?;
            let dpi = GetDpiForWindow(hwnd) as f32;
            let pf = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
            // software target: the GPU driver alone costs ~40 MB and ~25 threads, far more than a 344 px widget needs
            let props = D2D1_RENDER_TARGET_PROPERTIES { r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE, pixelFormat: pf, dpiX: dpi, dpiY: dpi, ..Default::default() };
            let hp = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U { width: rc.right.max(1) as u32, height: rc.bottom.max(1) as u32 },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = self.d2d.CreateHwndRenderTarget(&props, &hp)?;
            let bp = D2D1_BITMAP_PROPERTIES { pixelFormat: pf, dpiX: 96.0, dpiY: 96.0 };
            s.icons = Some(rt.CreateBitmap(D2D_SIZE_U { width: 32, height: 96 }, Some(ICONS.as_ptr() as _), 128, &bp)?);
            s.brush = Some(rt.CreateSolidColorBrush(&TEXT1, None)?);
            s.rt = Some(rt.clone());
            Ok(rt)
        }
    }

    /// Clear to transparent (Acrylic shows through), lay the tint, then the primitives.
    pub fn draw(&self, s: &mut Surface, hwnd: HWND, b: &Built, tint: f32) -> Result<()> {
        let rt = self.target(s, hwnd)?;
        unsafe {
            // WM_SIZE arrives while the app is borrowed (SetWindowPos inside relayout), so sync size here.
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc)?;
            let px = D2D_SIZE_U { width: rc.right.max(1) as u32, height: rc.bottom.max(1) as u32 };
            let dpi = GetDpiForWindow(hwnd) as f32;
            let (mut dx, mut dy) = (0.0, 0.0);
            rt.GetDpi(&mut dx, &mut dy);
            if rt.GetPixelSize() != px || dx != dpi {
                rt.SetDpi(dpi, dpi);
                rt.Resize(&px)?;
            }
        }
        let (Some(br), Some(icons)) = (s.brush.clone(), s.icons.clone()) else { return Ok(()) };
        unsafe {
            rt.BeginDraw();
            paint_prims(&rt, &br, &icons, b, rgba(20, 20, 21, tint), 0.0);
            if rt.EndDraw(None, None).is_err() {
                *s = Surface::default(); // D2DERR_RECREATE_TARGET: rebuild and paint again right away
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        Ok(())
    }
}

/// Clear to transparent, lay the background, then the primitives. Between BeginDraw and EndDraw.
unsafe fn paint_prims(rt: &ID2D1RenderTarget, br: &ID2D1SolidColorBrush, icons: &ID2D1Bitmap, b: &Built, bg: D2D1_COLOR_F, radius: f32) {
    unsafe {
        rt.Clear(Some(&D2D1_COLOR_F::default()));
        let size = rt.GetSize();
        br.SetColor(&bg);
        rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(0.0, 0.0, size.width, size.height), radiusX: radius, radiusY: radius }, br);
        for p in &b.prims {
            match p {
                Prim::Fill(r, c, rad) => {
                    br.SetColor(c);
                    if *rad > 0.0 {
                        rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: *r, radiusX: *rad, radiusY: *rad }, br);
                    } else {
                        rt.FillRectangle(r, br);
                    }
                }
                Prim::Text(x, y, l, c) => {
                    br.SetColor(c);
                    rt.DrawTextLayout(Vector2 { X: *x, Y: *y }, l, br, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
                Prim::Icon(i, x, y) => {
                    let src = rect(0.0, *i as f32 * 32.0, 32.0, 32.0);
                    rt.DrawBitmap(icons, Some(&rect(*x, *y, 16.0, 16.0)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&src));
                }
            }
        }
    }
}

/// Per-pixel-alpha surface for the taskbar bar: Direct2D into a DIB, shown with UpdateLayeredWindow
/// (a layered child window gets no WM_PAINT, and Acrylic doesn't apply to child windows).
#[derive(Default)]
pub struct Layered {
    rt: Option<(ID2D1DCRenderTarget, ID2D1SolidColorBrush, ID2D1Bitmap)>,
    dib: Option<(HDC, HBITMAP, i32, i32)>,
}

impl Drop for Layered {
    fn drop(&mut self) {
        if let Some((dc, bmp, ..)) = self.dib.take() {
            unsafe { let _ = DeleteObject(bmp.into()); let _ = DeleteDC(dc); }
        }
    }
}

impl Gfx {
    /// `bg_alpha` must stay ≥ 1/255: fully transparent pixels let clicks fall through to the taskbar.
    pub fn draw_layered(&self, s: &mut Layered, hwnd: HWND, b: &Built, bg_alpha: f32) -> Result<()> {
        unsafe {
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc)?;
            let (w, h) = (rc.right.max(1), rc.bottom.max(1));
            if s.dib.as_ref().is_none_or(|d| (d.2, d.3) != (w, h)) {
                if let Some((dc, bmp, ..)) = s.dib.take() { let _ = DeleteObject(bmp.into()); let _ = DeleteDC(dc); }
                let dc = CreateCompatibleDC(None);
                let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
                let mut bits = std::ptr::null_mut();
                let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
                SelectObject(dc, bmp.into());
                s.dib = Some((dc, bmp, w, h));
            }
            let Some((dc, ..)) = s.dib else { return Ok(()) };
            if s.rt.is_none() {
                let pf = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
                let props = D2D1_RENDER_TARGET_PROPERTIES { r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE, pixelFormat: pf, ..Default::default() };
                let rt = self.d2d.CreateDCRenderTarget(&props)?;
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE); // ClearType fringes on a transparent surface
                let bp = D2D1_BITMAP_PROPERTIES { pixelFormat: pf, dpiX: 96.0, dpiY: 96.0 };
                let icons = rt.CreateBitmap(D2D_SIZE_U { width: 32, height: 96 }, Some(ICONS.as_ptr() as _), 128, &bp)?;
                let br = rt.CreateSolidColorBrush(&TEXT1, None)?;
                s.rt = Some((rt, br, icons));
            }
            let Some((rt, br, icons)) = &s.rt else { return Ok(()) };
            let dpi = GetDpiForWindow(hwnd) as f32;
            rt.SetDpi(dpi, dpi);
            rt.BindDC(dc, &rc)?;
            rt.BeginDraw();
            paint_prims(rt, br, icons, b, rgba(20, 20, 21, bg_alpha), 6.0);
            if rt.EndDraw(None, None).is_err() {
                s.rt = None;
                return Ok(());
            }
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            UpdateLayeredWindow(hwnd, None, None, Some(&SIZE { cx: w, cy: h }), Some(dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA)?;
        }
        Ok(())
    }
}

//! The small slider that appears when the volume or brightness keys are used,
//! in place of Windows' own.
use std::cell::RefCell;

use windows::{
    core::{w, HSTRING},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

use crate::{
    anim::{self, Frames, Spring},
    canvas::{make_font, rect, Canvas},
    quick,
    theme::Theme,
};

const TIMER_HIDE: usize = 1;
/// How long it stays after the last change.
const STAY: u32 = 1400;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum What {
    Volume,
    Brightness,
}

struct Osd {
    hwnd: HWND,
    bar: HWND,
    dpi: i32,
    on_top: bool,
    theme: Theme,
    fonts: [HFONT; 2], // text, glyphs
    canvas: Option<Canvas>,
    frames: Frames,
    what: What,
    level: f32,
    muted: bool,
    open: bool,
    drag: bool,
    at: Spring,
    shown: Spring,
}

thread_local!(static OSD: RefCell<Option<Osd>> = const { RefCell::new(None) });

fn with<R>(f: impl FnOnce(&mut Osd) -> R) -> Option<R> {
    OSD.with(|o| o.try_borrow_mut().ok()?.as_mut().map(f))
}

impl Osd {
    fn px(&self, v: i32) -> i32 {
        (v * self.dpi + 48) / 96
    }

    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Left and right end of the slider.
    fn track(&self) -> (i32, i32) {
        (self.px(50), self.px(210))
    }

    fn paint(&mut self, dc: HDC) -> bool {
        let (w, h) = (self.px(260), self.px(48));
        if self.canvas.as_ref().is_none_or(|c| (c.w, c.h) != (w, h)) {
            self.canvas = Canvas::new(w, h, None);
        }
        let Some(mut c) = self.canvas.take() else { return false };
        self.frames.begin();
        self.frames.fade(&mut self.shown, self.open, if self.open { anim::NORMAL } else { anim::SLOW * 0.5 });
        if self.drag {
            self.at = Spring::new(self.level); // sticks to the finger
        }
        self.frames.ease(&mut self.at, self.level, anim::QUICK, 0.002);
        let t = self.theme;
        c.opacity = self.shown.at;
        c.shift = (0.0, 0.0);
        c.glass(&t, None);
        c.shift = (0.0, (1.0 - self.shown.at) * self.px(if self.on_top { -14 } else { 14 }) as f32);
        let glyph = match self.what {
            What::Brightness => "\u{E706}",
            What::Volume => volume_glyph(self.level, self.muted),
        };
        c.text(self.fonts[1], glyph, rect(self.px(8), 0, self.px(36), h), t.fg, DT_CENTER);
        let (x0, x1) = self.track();
        slider(&mut c, &t, (x0, x1, h / 2), self.at.at, self.px(5), 0.0, self.muted && self.what == What::Volume);
        let n = (self.level * 100.0).round().to_string();
        c.text(self.fonts[0], &n, rect(x1, 0, w - x1, h), t.fg, DT_CENTER);
        c.show(dc);
        self.canvas = Some(c);
        self.frames.end()
    }
}

pub fn volume_glyph(level: f32, muted: bool) -> &'static str {
    match (muted, (level * 100.0).round() as i32) {
        (true, _) => "\u{E74F}",
        (_, 0) => "\u{E992}",
        (_, 1..=33) => "\u{E993}",
        (_, 34..=66) => "\u{E994}",
        _ => "\u{E995}",
    }
}

/// A slider from x0 to x1 around the line y. `grow` makes the knob bigger.
pub fn slider(c: &mut Canvas, t: &Theme, (x0, x1, y): (i32, i32, i32), level: f32, thick: i32, grow: f32, dim: bool) {
    let strength = if dim { 0.35 } else { 1.0 };
    let top = y - thick / 2;
    c.round(rect(x0, top, x1 - x0, thick), thick as f32 / 2.0, t.fg, 0.16);
    let at = x0 as f32 + (x1 - x0) as f32 * level.clamp(0.0, 1.0);
    let light = |rgb| crate::canvas::lerp(rgb, 0xFFFFFF, 0.15);
    c.fade_at([x0 as f32, top as f32, at.max((x0 + thick) as f32), (top + thick) as f32], thick as f32 / 2.0, (light(t.wash[0]), light(t.wash[2])), strength);
    let (k, y) = (thick as f32 * 1.4 + grow, top as f32 + thick as f32 / 2.0);
    c.fade_at([at - k, y - k, at + k, y + k], k, (0xFFFFFF, 0xFFFFFF), strength);
}

pub fn create(bar: HWND, inst: HINSTANCE) -> windows::core::Result<()> {
    unsafe {
        let class = w!("LightBarLevel");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, hCursor: LoadCursorW(None, IDC_ARROW)?, lpszClassName: class, ..Default::default() });
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(ex, class, &HSTRING::from("LightBar level"), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None)?;
        OSD.set(Some(Osd {
            hwnd,
            bar,
            dpi: 0,
            on_top: false,
            theme: Theme::read(),
            fonts: Default::default(),
            canvas: None,
            frames: Frames::new("level"),
            what: What::Volume,
            level: 0.0,
            muted: false,
            open: false,
            drag: false,
            at: Spring::default(),
            shown: Spring::default(),
        }));
    }
    Ok(())
}

/// Show a level, or change the one that is showing.
pub fn show(what: What, level: f32, muted: bool, dpi: i32, on_top: bool) {
    let Some((hwnd, bar, fresh, size, gap)) = with(|o| {
        if o.dpi != dpi {
            o.dpi = dpi;
            for f in o.fonts.iter().filter(|f| !f.is_invalid()) {
                unsafe {
                    let _ = DeleteObject((*f).into());
                }
            }
            o.fonts = [make_font(w!("Segoe UI Variable Text"), o.px(14), 600), make_font(w!("Segoe Fluent Icons"), o.px(17), 400)];
        }
        let fresh = !std::mem::replace(&mut o.open, true);
        if fresh {
            o.theme = Theme::read();
            o.theme.apply(o.hwnd, true);
        }
        if (fresh && o.shown.at == 0.0) || o.what != what {
            o.at = Spring::new(level); // nothing to slide from
        }
        (o.what, o.level, o.muted, o.on_top) = (what, level, muted, on_top);
        o.redraw();
        (o.hwnd, o.bar, fresh, (o.px(260), o.px(48)), o.px(8))
    }) else {
        return;
    };
    unsafe {
        if fresh {
            let mut b = RECT::default();
            let _ = GetWindowRect(bar, &mut b);
            let y = if on_top { b.bottom + gap } else { b.top - gap - size.1 };
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), (b.left + b.right - size.0) / 2, y, size.0, size.1, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        SetTimer(Some(hwnd), TIMER_HIDE, STAY, None);
    }
}

pub fn hide() {
    with(|o| {
        (o.open, o.drag) = (false, false);
        o.redraw();
    });
}

/// Set the level by hand.
fn change(to: f32) {
    let to = to.clamp(0.0, 1.0);
    let what = with(|o| {
        o.level = to;
        o.muted = false;
        o.redraw();
        unsafe {
            SetTimer(Some(o.hwnd), TIMER_HIDE, STAY, None);
        }
        o.what
    });
    match what {
        Some(What::Volume) => crate::set_volume(to),
        Some(What::Brightness) => quick::send(quick::Cmd::Brightness(to)),
        None => {}
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let level = |x: i32| with(|o| (x - o.track().0) as f32 / (o.track().1 - o.track().0) as f32);
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let moving = with(|o| o.paint(dc));
            let _ = EndPaint(hwnd, &ps);
            if moving == Some(true) {
                anim::next_frame(hwnd);
            } else if with(|o| !o.open) == Some(true) {
                let _ = ShowWindow(hwnd, SW_HIDE);
                with(|o| o.canvas = None);
            }
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            with(|o| o.drag = true);
            SetCapture(hwnd);
            if let Some(v) = level(lp.0 as i16 as i32) {
                change(v);
            }
        }
        WM_MOUSEMOVE => {
            if with(|o| o.drag) == Some(true) {
                if let Some(v) = level(lp.0 as i16 as i32) {
                    change(v);
                }
            }
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
        }
        WM_CAPTURECHANGED => drop(with(|o| o.drag = false)),
        WM_MOUSEWHEEL => {
            let by = if (wp.0 >> 16) as i16 > 0 { 0.02 } else { -0.02 };
            if let Some(v) = with(|o| o.level + by) {
                change(v);
            }
        }
        WM_TIMER => {
            // Wait while the mouse is on it.
            let (mut m, mut r) = (POINT::default(), RECT::default());
            let _ = GetCursorPos(&mut m);
            let _ = GetWindowRect(hwnd, &mut r);
            if with(|o| o.drag) != Some(true) && !crate::canvas::inside(&r, m.x, m.y) {
                let _ = KillTimer(Some(hwnd), TIMER_HIDE);
                hide();
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

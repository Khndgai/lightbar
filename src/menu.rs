//! Right-click menus made of the same glass as the bar, with submenus and
//! keyboard control. They behave like Windows' own: `run` returns the choice.
use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

use windows::{
    core::{w, HSTRING},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{Controls::WM_MOUSELEAVE, HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

use crate::{
    anim::{self, Frames, Spring},
    canvas::{lerp, make_font, rect, Canvas},
    theme::Theme,
};

/// Put this in front of a label to show a tick next to it.
pub const TICK: char = '\u{1}';
/// A label starting with this opens a submenu, which `END` closes.
pub const SUB: char = '\u{2}';
pub const END: char = '\u{3}';

/// How long the mouse rests on a row before its submenu opens.
const REST: Duration = Duration::from_millis(140);

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Item { id: usize, label: String, ticked: bool },
    Sub { label: String, rows: Vec<Row> },
    Gap,
}

impl Row {
    fn label(&self) -> &str {
        match self {
            Row::Item { label, .. } | Row::Sub { label, .. } => label,
            Row::Gap => "",
        }
    }
}

/// Turn the flat list into rows, taking submenus along.
fn read(items: &mut std::slice::Iter<(usize, String)>) -> Vec<Row> {
    let mut rows = vec![];
    while let Some((id, label)) = items.next() {
        if label.starts_with(END) {
            break;
        }
        rows.push(if let Some(name) = label.strip_prefix(SUB) {
            Row::Sub { label: name.into(), rows: read(items) }
        } else if label.is_empty() {
            Row::Gap
        } else {
            let plain = label.strip_prefix(TICK);
            Row::Item { id: *id, label: plain.unwrap_or(label).into(), ticked: plain.is_some() }
        });
    }
    rows
}

/// One open menu window. A submenu is another one, further along the list.
struct Level {
    hwnd: HWND,
    rows: Vec<Row>,
    from: usize, // the row of the menu before it that opened this one
    dpi: i32,
    row: i32, // height of one row
    theme: Theme,
    fonts: [HFONT; 2], // text, glyphs
    canvas: Option<Canvas>,
    frames: Frames,
    shown: Spring,
    slide: (f32, f32), // where it slides in from
    open: bool,
    hot: Option<usize>,
    glow: Vec<Spring>,
}

thread_local! {
    /// Open menus in order, plus any that are still fading out.
    static LEVELS: RefCell<Vec<Level>> = const { RefCell::new(Vec::new()) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static DONE: Cell<Option<usize>> = const { Cell::new(None) };
    /// The row the mouse went to last, and when.
    static RESTING: Cell<Option<(Instant, isize, usize)>> = const { Cell::new(None) };
    static MOUSE: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    static FONTS: Cell<(i32, [HFONT; 2])> = const { Cell::new((0, [HFONT(std::ptr::null_mut()); 2])) };
}

fn with<R>(hwnd: HWND, f: impl FnOnce(&mut Level) -> R) -> Option<R> {
    LEVELS.with(|l| l.try_borrow_mut().ok()?.iter_mut().find(|l| l.hwnd == hwnd).map(f))
}

/// The windows of the menus that are open, first to last.
fn chain() -> Vec<HWND> {
    LEVELS.with_borrow(|l| l.iter().filter(|l| l.open).map(|l| l.hwnd).collect())
}

fn fonts(dpi: i32) -> [HFONT; 2] {
    let (old, mut f) = FONTS.get();
    if old != dpi {
        for font in f.iter().filter(|f| !f.is_invalid()) {
            unsafe {
                let _ = DeleteObject((*font).into());
            }
        }
        let px = |v: i32| (v * dpi + 48) / 96;
        f = [make_font(w!("Segoe UI Variable Text"), px(14), 400), make_font(w!("Segoe Fluent Icons"), px(12), 400)];
        FONTS.set((dpi, f));
    }
    f
}

impl Level {
    fn px(&self, v: i32) -> i32 {
        (v * self.dpi + 48) / 96
    }

    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn has_ticks(&self) -> bool {
        self.rows.iter().any(|r| matches!(r, Row::Item { ticked: true, .. }))
    }

    /// Where the words start.
    fn indent(&self) -> i32 {
        self.px(if self.has_ticks() { 42 } else { 18 })
    }

    fn height(&self, r: &Row) -> i32 {
        if *r == Row::Gap { self.row * 3 / 10 } else { self.row }
    }

    fn place(&self, i: usize, w: i32) -> RECT {
        let y = self.px(6) + self.rows[..i].iter().map(|r| self.height(r)).sum::<i32>();
        rect(self.px(6), y, w - self.px(12), self.height(&self.rows[i]))
    }

    /// The size it needs, squeezing the rows if there are too many.
    fn measure(&mut self, most: i32) -> Option<(i32, i32)> {
        let mut c = Canvas::new(8, 8, None)?;
        let words = self.rows.iter().map(|r| c.text_width(self.fonts[0], r.label())).max().unwrap_or(0);
        let sub = self.rows.iter().any(|r| matches!(r, Row::Sub { .. }));
        let w = self.indent() + words.min(self.px(340)) + self.px(if sub { 44 } else { 24 });
        let tall = |l: &Level| l.px(12) + l.rows.iter().map(|r| l.height(r)).sum::<i32>();
        self.row = self.px(34);
        while tall(self) > most && self.row > self.px(16) {
            self.row -= 1;
        }
        Some((w.max(self.px(150)), tall(self)))
    }

    fn at(&self, x: i32, y: i32) -> Option<usize> {
        let mut size = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut size);
        }
        (0..self.rows.len()).find(|i| self.rows[*i] != Row::Gap && crate::canvas::inside(&self.place(*i, size.right), x, y))
    }

    /// Returns true if something is still moving.
    fn paint(&mut self, dc: HDC) -> bool {
        let mut size = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut size);
        }
        let (w, h) = (size.right, size.bottom);
        if self.canvas.is_none() {
            self.canvas = Canvas::new(w, h, None);
        }
        let Some(mut c) = self.canvas.take() else { return false };
        self.frames.begin();
        self.frames.fade(&mut self.shown, self.open, if self.open { anim::NORMAL } else { anim::QUICK });
        for (i, g) in self.glow.iter_mut().enumerate() {
            self.frames.fade(g, self.hot == Some(i), anim::QUICK);
        }
        let t = self.theme;
        let away = 1.0 - self.shown.at;
        c.opacity = self.shown.at;
        c.shift = (0.0, 0.0);
        c.glass(&t, None);
        c.shift = (self.slide.0 * away, self.slide.1 * away);
        let indent = self.indent();
        for (i, row) in self.rows.iter().enumerate().filter(|(_, r)| **r != Row::Gap) {
            let r = self.place(i, w);
            c.round(r, self.px(10) as f32, t.fg, 0.11 * self.glow[i].at);
            if let Row::Item { ticked: true, .. } = row {
                let s = self.px(18).min(self.row);
                let badge = rect(r.left + self.px(9), (r.top + r.bottom - s) / 2, s, s);
                let color = (lerp(t.wash[0], 0xFFFFFF, 0.12), lerp(t.wash[2], 0xFFFFFF, 0.12));
                c.fade(badge, self.px(6) as f32, color, 0.95);
                c.text(self.fonts[1], "\u{E73E}", badge, 0xFFFFFF, DT_CENTER);
            }
            let arrow = self.px(if matches!(row, Row::Sub { .. }) { 30 } else { 8 });
            c.text(self.fonts[0], row.label(), rect(indent, r.top, r.right - arrow - indent, r.bottom - r.top), t.fg, DT_LEFT);
            if let Row::Sub { .. } = row {
                c.text(self.fonts[1], "\u{E76C}", rect(r.right - arrow, r.top, arrow, r.bottom - r.top), t.dim, DT_CENTER);
            }
        }
        c.show(dc);
        self.canvas = Some(c);
        self.frames.end()
    }
}

/// Where to put a new menu.
enum Spot {
    Mouse(HWND),
    Beside(HWND, usize),
}

fn open(rows: Vec<Row>, spot: Spot, dpi: i32) -> Option<HWND> {
    let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
    let class = w!("LightBarMenu");
    let (mut m, mut screen) = (POINT::default(), MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() });
    let hwnd = unsafe {
        let inst = HINSTANCE::from(GetModuleHandleW(None).ok()?);
        // Does nothing the second time.
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, hCursor: LoadCursorW(None, IDC_ARROW).ok()?, lpszClassName: class, ..Default::default() });
        let _ = GetCursorPos(&mut m);
        let _ = GetMonitorInfoW(MonitorFromPoint(m, MONITOR_DEFAULTTONEAREST), &mut screen);
        CreateWindowExW(ex, class, &HSTRING::from("LightBar menu"), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None).ok()?
    };
    let mut theme = Theme::read();
    theme.apply(hwnd, true);
    theme.over_text();
    let glow = vec![Spring::default(); rows.len()];
    let mut l = Level {
        hwnd, rows, from: 0, dpi, row: 0, theme, fonts: fonts(dpi), canvas: None, frames: Frames::new("menu"),
        shown: Spring::default(), slide: (0.0, 0.0), open: true, hot: None, glow,
    };
    let (gap, s) = (l.px(8), screen.rcMonitor);
    let Some((w, h)) = l.measure(s.bottom - s.top - gap * 2 - l.px(52)) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return None;
    };
    let mut o = RECT::default();
    let (x, y) = match spot {
        Spot::Mouse(owner) => {
            unsafe {
                let _ = GetWindowRect(owner, &mut o);
            }
            if crate::is_bar(owner) {
                o = crate::bar_place(); // it may still be sliding
            }
            let is_bar = crate::is_bar(owner);
            let (above, below) = if is_bar { (o.top - gap - h, o.bottom + gap) } else { (m.y - h, m.y) };
            let up = if is_bar { o.top - s.top > s.bottom - o.bottom } else { below + h > s.bottom - gap };
            l.slide.1 = l.px(if up { 18 } else { -18 }) as f32;
            (m.x, if up { above } else { below })
        }
        Spot::Beside(parent, from) => {
            unsafe {
                let _ = GetWindowRect(parent, &mut o);
            }
            l.from = from;
            let top = with(parent, |p| p.place(from, 0).top).unwrap_or(0);
            let (near, right) = (l.px(4), o.right + l.px(4));
            let fits = right + w <= s.right - gap;
            l.slide.0 = l.px(if fits { -12 } else { 12 }) as f32;
            // Stay clear of the bar, just like the menu it belongs to.
            let y = (o.top + top - l.px(6)).min(if o.bottom - h >= s.top + gap { o.bottom - h } else { i32::MAX });
            (if fits { right } else { o.left - near - w }, y)
        }
    };
    let x = x.min(s.right - gap - w).max(s.left + gap);
    let y = y.min(s.bottom - gap - h).max(s.top + gap);
    LEVELS.with_borrow_mut(|v| v.push(l));
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    Some(hwnd)
}

/// Fade out every open menu after the first `keep`.
fn close(keep: usize) {
    LEVELS.with_borrow_mut(|v| {
        for l in v.iter_mut().filter(|l| l.open).skip(keep) {
            l.open = false;
            l.redraw();
        }
    });
}

/// Highlight a row, and the rows that lead to it.
fn point_at(hwnd: HWND, row: Option<usize>) {
    LEVELS.with_borrow_mut(|v| {
        let mut open: Vec<&mut Level> = v.iter_mut().filter(|l| l.open).collect();
        let Some(n) = open.iter().position(|l| l.hwnd == hwnd) else { return };
        // The mouse leaving a submenu says nothing about the menus before it.
        for i in if row.is_some() { 0 } else { n }..=n {
            // Nothing pointed at: stay on the row whose submenu is open.
            let to = if i < n { Some(open[i + 1].from) } else { row.or(open.get(i + 1).map(|c| c.from)) };
            if open[i].hot != to {
                open[i].hot = to;
                open[i].redraw();
            }
        }
    });
}

/// Open the submenu of a row, or close the one of another row.
fn follow(hwnd: HWND, row: usize) -> bool {
    let chain = chain();
    let Some(n) = chain.iter().position(|h| *h == hwnd) else { return false };
    if chain.get(n + 1).and_then(|c| with(*c, |l| l.from)) == Some(row) {
        return true;
    }
    close(n + 1);
    let sub = with(hwnd, |l| match l.rows.get(row) {
        Some(Row::Sub { rows, .. }) => Some((rows.clone(), l.dpi)),
        _ => None,
    });
    let Some(Some((rows, dpi))) = sub else { return false };
    open(rows, Spot::Beside(hwnd, row), dpi).is_some()
}

fn choose(hwnd: HWND, row: usize) {
    match with(hwnd, |l| l.rows.get(row).cloned()) {
        Some(Some(Row::Item { id, .. })) => DONE.set(Some(id)),
        Some(Some(Row::Sub { .. })) => drop(follow(hwnd, row)),
        _ => {}
    }
}

/// The next row from `at` that can be chosen, going round at the ends.
fn step(rows: &[Row], at: Option<usize>, by: i32) -> Option<usize> {
    let n = rows.len() as i32;
    let start = at.map_or(if by > 0 { -1 } else { n }, |i| i as i32);
    (1..=n).map(|k| (start + k * by).rem_euclid(n) as usize).find(|i| rows[*i] != Row::Gap)
}

fn key(k: VIRTUAL_KEY) {
    let chain = chain();
    let Some(last) = chain.last().copied() else { return };
    let hot = with(last, |l| l.hot).flatten();
    let go = |at: Option<usize>, by: i32| {
        RESTING.set(None);
        point_at(last, with(last, |l| step(&l.rows, at, by)).flatten());
    };
    match k {
        VK_DOWN => go(hot, 1),
        VK_UP => go(hot, -1),
        VK_HOME => go(None, 1),
        VK_END => go(None, -1),
        VK_RETURN | VK_SPACE | VK_RIGHT => {
            let Some(row) = hot else { return go(None, 1) };
            let sub = with(last, |l| matches!(l.rows.get(row), Some(Row::Sub { .. }))) == Some(true);
            if sub {
                if follow(last, row) {
                    key(VK_HOME); // straight to its first row
                }
            } else if k != VK_RIGHT {
                choose(last, row);
            }
        }
        VK_LEFT if chain.len() > 1 => close(chain.len() - 1),
        VK_ESCAPE if chain.len() > 1 => close(chain.len() - 1),
        VK_ESCAPE | VK_MENU | VK_F10 => DONE.set(Some(0)),
        _ => {}
    }
}

/// Was a mouse button pressed on something that isn't ours?
fn clicked_away() -> bool {
    unsafe {
        // Ask about each, because asking also resets it.
        let pressed = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].map(|b| GetAsyncKeyState(b.0 as i32) != 0);
        let mut m = POINT::default();
        let _ = GetCursorPos(&mut m);
        pressed.contains(&true) && GetWindowThreadProcessId(WindowFromPoint(m), None) != GetCurrentThreadId()
    }
}

pub fn is_open() -> bool {
    BUSY.get()
}

/// Shows a menu at the mouse and returns the chosen id (0 = nothing). An empty
/// label leaves a gap.
pub fn run(owner: HWND, items: &[(usize, String)]) -> usize {
    if items.is_empty() || BUSY.replace(true) {
        return 0;
    }
    DONE.set(None);
    RESTING.set(None);
    let mut restore = true;
    unsafe {
        let mut m = POINT::default();
        let _ = GetCursorPos(&mut m);
        MOUSE.set((m.x, m.y));
        let before = GetForegroundWindow();
        let _ = SetForegroundWindow(owner); // so it hears the keyboard
        let front = GetForegroundWindow();
        clicked_away(); // forget the click that got us here
        let root = open(read(&mut items.iter()), Spot::Mouse(owner), GetDpiForWindow(owner).max(96) as i32);
        if let Some(root) = root {
            SetTimer(Some(root), 1, 15, None); // wakes the loop below
        } else {
            DONE.set(Some(0));
        }
        let mut msg = MSG::default();
        while DONE.get().is_none() {
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                PostQuitMessage(msg.wParam.0 as i32); // the bar is closing
                break;
            }
            let ours = chain().contains(&msg.hwnd);
            match msg.message {
                WM_KEYDOWN | WM_SYSKEYDOWN => key(VIRTUAL_KEY(msg.wParam.0 as u16)),
                WM_KEYFIRST..=WM_KEYLAST => {}
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN if !ours => {
                    // Close, and let the bar or start menu have the click.
                    DONE.set(Some(0));
                    let _ = PostMessageW(Some(msg.hwnd), msg.message, msg.wParam, msg.lParam);
                }
                WM_MOUSEFIRST..=WM_MOUSELAST if !ours => {}
                _ => drop(DispatchMessageW(&msg)),
            }
            if let Some((_, menu, row)) = RESTING.get().filter(|r| r.0.elapsed() >= REST) {
                RESTING.set(None);
                follow(HWND(menu as _), row);
            }
            let now = GetForegroundWindow();
            let left = !now.is_invalid() && now != front && now != owner;
            if DONE.get().is_none() && (left || !IsWindow(Some(owner)).as_bool() || clicked_away()) {
                restore = false; // whatever was clicked gets the focus
                DONE.set(Some(0));
            }
        }
        close(0); // they fade out on their own
        let id = DONE.take().unwrap_or(0);
        if id == 0 && restore && GetForegroundWindow() == owner {
            let _ = SetForegroundWindow(before); // cancelled: give focus back
        }
        BUSY.set(false);
        id
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let moving = with(hwnd, |l| l.paint(dc));
            let _ = EndPaint(hwnd, &ps);
            if moving == Some(true) {
                anim::next_frame(hwnd);
            } else if with(hwnd, |l| !l.open) == Some(true) {
                let _ = DestroyWindow(hwnd);
            }
        }
        WM_DESTROY => {
            anim::forget(hwnd);
            LEVELS.with(|v| {
                if let Ok(mut v) = v.try_borrow_mut() {
                    v.retain(|l| l.hwnd != hwnd);
                }
            });
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut t);
            // Windows also sends this when a window appears under a still mouse.
            let mut m = POINT::default();
            let _ = GetCursorPos(&mut m);
            if MOUSE.replace((m.x, m.y)) == (m.x, m.y) {
                return LRESULT(0);
            }
            if let Some((now, before)) = with(hwnd, |l| (l.at(x, y), l.hot)) {
                point_at(hwnd, now);
                if let Some(row) = now.filter(|_| now != before) {
                    RESTING.set(Some((Instant::now(), hwnd.0 as isize, row)));
                }
            }
        }
        WM_MOUSELEAVE => {
            // Moving on to a submenu must not reopen or close anything.
            if RESTING.get().is_some_and(|r| r.1 == hwnd.0 as isize) {
                RESTING.set(None);
            }
            point_at(hwnd, None);
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            if let Some(Some(row)) = with(hwnd, |l| l.at(x, y).filter(|_| l.open)) {
                RESTING.set(None);
                choose(hwnd, row);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_submenus_ticks_and_steps_over_gaps() {
        let s = |t: &str| t.to_string();
        let list = [(0, format!("{SUB}Glass")), (7, format!("{TICK}Clear")), (8, s("Solid")), (0, END.to_string()), (0, s("")), (3, s("Exit"))];
        let rows = read(&mut list.iter());
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], Row::Sub { label: s("Glass"), rows: vec![Row::Item { id: 7, label: s("Clear"), ticked: true }, Row::Item { id: 8, label: s("Solid"), ticked: false }] });
        assert_eq!(rows[2], Row::Item { id: 3, label: s("Exit"), ticked: false });
        assert_eq!(step(&rows, None, 1), Some(0));
        assert_eq!(step(&rows, Some(0), 1), Some(2));
        assert_eq!(step(&rows, Some(2), 1), Some(0));
        assert_eq!(step(&rows, None, -1), Some(2));
        assert_eq!(step(&[], None, 1), None);
    }
}

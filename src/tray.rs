//! Tray icons. Apps send these to the window that calls itself the taskbar, so
//! we put one of our own in front of Explorer's, note what goes past, and hand
//! every message on to Explorer. It runs on its own thread: apps wait for an
//! answer, so it must never be busy.
use std::{
    cell::Cell,
    ffi::c_void,
    sync::{
        atomic::{AtomicIsize, Ordering},
        Mutex,
    },
};

use windows::{
    core::{w, GUID, PCWSTR},
    Win32::{
        Foundation::*,
        System::{DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW},
        UI::{
            Input::KeyboardAndMouse::GetDoubleClickTime, Shell::NIN_SELECT, WindowsAndMessaging::*,
        },
    },
};

use crate::apps::{self, Icon};

/// How our window is told apart from Explorer's, which has the same class.
pub const TITLE: PCWSTR = w!("LightBarTray");

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static BAR: AtomicIsize = AtomicIsize::new(0);
/// Where each icon is on screen, for apps that ask.
pub static PLACES: Mutex<Vec<(Key, RECT)>> = Mutex::new(Vec::new());

/// What identifies an icon: its window and number, or a fixed id.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    Number(isize, u32),
    Id(GUID),
}

pub struct TrayIcon {
    pub key: Key,
    pub window: HWND,
    number: u32,
    message: u32,
    version: u32,
    pub icon: Option<Icon>,
    pub tip: String,
    hidden: bool,
}

/// One message from an app. Fields it didn't mention are None.
#[derive(Default)]
pub struct Change {
    what: u32,
    key: Option<Key>,
    window: isize,
    number: u32,
    message: Option<u32>,
    icon: Option<Option<Icon>>,
    tip: Option<String>,
    hidden: Option<bool>,
    version: u32,
}

/// Our own "please end"; WM_CLOSE to a taskbar means something else.
const STOP: u32 = WM_APP + 1;

const ADD: u32 = 0;
const MODIFY: u32 = 1;
const DELETE: u32 = 2;
const SET_VERSION: u32 = 4;

impl Change {
    pub fn fit(&mut self, size: i32) {
        if let Some(Some(i)) = &mut self.icon {
            *i = i.fit(size);
        }
    }
}

/// Reads the fixed 32-bit layout apps send, whatever the PC. Returns None for
/// anything that doesn't look right.
fn parse(data: &[u8], icon: impl Fn(usize) -> Option<Icon>) -> Option<Change> {
    let int = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    if int(0)? != 0x3475_3423 {
        return None;
    }
    let what = int(4)?;
    const NID: usize = 8;
    let size = int(NID)? as usize;
    let field = |at: usize| if at + 4 <= size.max(24) { int(NID + at) } else { None };
    let handle = |v: u32| v as i32 as isize; // window handles are sign-extended
    let window = handle(int(NID + 4)?);
    let number = int(NID + 8)?;
    let flags = int(NID + 12)?;
    let text = |at: usize, max: usize| {
        let bytes = data.get(NID + at..)?;
        let units: Vec<u16> = bytes.chunks_exact(2).take(max).map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|c| *c != 0).collect();
        Some(String::from_utf16_lossy(&units))
    };
    let guid = || {
        let g = data.get(NID + 936..NID + 952)?;
        Some(GUID {
            data1: u32::from_le_bytes(g[..4].try_into().ok()?),
            data2: u16::from_le_bytes(g[4..6].try_into().ok()?),
            data3: u16::from_le_bytes(g[6..8].try_into().ok()?),
            data4: g[8..].try_into().ok()?,
        })
    };
    let key = if flags & 0x20 != 0 && size >= 952 { Key::Id(guid()?) } else { Key::Number(window, number) };
    let state = field(280).zip(field(284)).filter(|_| flags & 8 != 0);
    Some(Change {
        what,
        key: Some(key),
        window,
        number,
        message: (flags & 1 != 0).then(|| int(NID + 16)).flatten(),
        icon: (flags & 2 != 0).then(|| int(NID + 20)).flatten().map(|h| icon(handle(h) as usize)),
        tip: (flags & 4 != 0).then(|| text(24, if size <= 152 { 64 } else { 128 })).flatten(),
        hidden: state.filter(|(_, mask)| mask & 1 != 0).map(|(s, _)| s & 1 != 0),
        version: field(800).unwrap_or(0),
    })
}

/// Keep the list up to date. Returns true if something visible changed.
pub fn apply(list: &mut Vec<TrayIcon>, c: Change) -> bool {
    let Some(key) = c.key else { return false };
    // Windows' own volume, network, battery and notification icons: the bar
    // already has those.
    if let Key::Id(g) = key {
        if (0x7820_ae73..=0x7820_ae76).contains(&g.data1) {
            return false;
        }
    }
    let at = list.iter().position(|i| i.key == key);
    match (c.what, at) {
        (DELETE, Some(i)) => drop(list.remove(i)),
        (SET_VERSION, Some(i)) => {
            list[i].version = c.version;
            return false;
        }
        (ADD | MODIFY, _) => {
            if at.is_none() {
                if c.what == MODIFY && c.icon.is_none() {
                    return false; // not enough to show anything
                }
                list.push(TrayIcon {
                    key,
                    window: HWND(c.window as _),
                    number: c.number,
                    message: 0,
                    version: 0,
                    icon: None,
                    tip: String::new(),
                    hidden: false,
                });
            }
            let i = &mut list[at.unwrap_or(0)..];
            let i = if at.is_some() { &mut i[0] } else { i.last_mut().unwrap() };
            i.window = HWND(c.window as _);
            i.number = c.number;
            i.message = c.message.unwrap_or(i.message);
            i.hidden = c.hidden.unwrap_or(i.hidden);
            if let Some(t) = c.tip {
                i.tip = t;
            }
            if let Some(p) = c.icon {
                i.icon = p;
            }
        }
        _ => return false,
    }
    true
}

impl TrayIcon {
    pub fn is_shown(&self) -> bool {
        !self.hidden && self.icon.is_some()
    }

    pub fn is_alive(&self) -> bool {
        unsafe { IsWindow(Some(self.window)).as_bool() }
    }

    fn tell(&self, event: u32) {
        if self.message == 0 {
            return;
        }
        let (w, l) = if self.version >= 4 {
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
            }
            ((p.x as u16 as usize) | (p.y as u16 as usize) << 16, (event & 0xffff) as isize | (self.number as u16 as isize) << 16)
        } else {
            (self.number as usize, event as isize)
        };
        unsafe {
            let _ = PostMessageW(Some(self.window), self.message, WPARAM(w), LPARAM(l));
        }
    }

    /// Pass on a mouse event the way Explorer does.
    pub fn mouse(&self, event: u32) {
        thread_local!(static LAST: Cell<(isize, u32, i32)> = const { Cell::new((0, 0, 0)) });
        unsafe {
            if event != WM_MOUSEMOVE {
                // Let the app bring its menu or window to the front.
                let mut process = 0;
                GetWindowThreadProcessId(self.window, Some(&mut process));
                let _ = AllowSetForegroundWindow(process);
            }
            let now = GetMessageTime();
            let event = if event == WM_LBUTTONDOWN {
                let (w, n, t) = LAST.get();
                let twice = (w, n) == (self.window.0 as isize, self.number) && now.wrapping_sub(t) as u32 <= GetDoubleClickTime();
                LAST.set(if twice { (0, 0, 0) } else { (self.window.0 as isize, self.number, now) });
                if twice { WM_LBUTTONDBLCLK } else { event }
            } else {
                event
            };
            self.tell(event);
            if self.version >= 3 {
                match event {
                    WM_LBUTTONUP => self.tell(NIN_SELECT),
                    WM_RBUTTONUP => self.tell(WM_CONTEXTMENU),
                    _ => {}
                }
            }
        }
    }
}

/// Explorer's own taskbar window, never ours.
pub fn explorers() -> Option<HWND> {
    unsafe {
        let mut last = None;
        loop {
            let h = FindWindowExW(None, last, w!("Shell_TrayWnd"), PCWSTR::null()).ok()?;
            if apps::title(h) != "LightBarTray" {
                return Some(h);
            }
            last = Some(h);
        }
    }
}

/// Start listening, and ask every app to announce its icons again. `msg`
/// arrives at the bar with a boxed `Change`.
pub fn start(bar: HWND, msg: u32) {
    if WINDOW.load(Ordering::Relaxed) != 0 {
        return;
    }
    BAR.store(bar.0 as isize, Ordering::Relaxed);
    WINDOW.store(-1, Ordering::Relaxed);
    std::thread::spawn(move || unsafe {
        MSG_ID.set(msg);
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let inst = HINSTANCE::from(inst);
        for (class, f) in [(w!("Shell_TrayWnd"), proc as unsafe extern "system" fn(_, _, _, _) -> _), (w!("TrayNotifyWnd"), plain)] {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(f), hInstance: inst, lpszClassName: class, ..Default::default() });
        }
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        let Ok(h) = CreateWindowExW(ex, w!("Shell_TrayWnd"), TITLE, WS_POPUP, 0, 0, 1, 1, None, None, Some(inst), None) else {
            WINDOW.store(0, Ordering::Relaxed);
            return;
        };
        // Some apps look for this inside the taskbar before adding an icon.
        let _ = CreateWindowExW(Default::default(), w!("TrayNotifyWnd"), None, WS_CHILD, 0, 0, 1, 1, Some(h), None, Some(inst), None);
        WINDOW.store(h.0 as isize, Ordering::Relaxed);
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = SendNotifyMessageW(HWND_BROADCAST, RegisterWindowMessageW(w!("TaskbarCreated")), WPARAM(0), LPARAM(0));
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            DispatchMessageW(&m);
        }
        WINDOW.store(0, Ordering::Relaxed);
    });
}

/// Step aside. Explorer heard everything too, so it simply carries on.
pub fn stop() {
    let h = WINDOW.load(Ordering::Relaxed);
    if h > 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), STOP, WPARAM(0), LPARAM(0));
        }
    }
}

/// Apps talk to the frontmost taskbar, so make sure that is ours.
pub fn stay_in_front() {
    let h = WINDOW.load(Ordering::Relaxed);
    unsafe {
        if h > 0 && FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).is_ok_and(|f| f.0 as isize != h) {
            let _ = SetWindowPos(HWND(h as _), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
}

/// Match the bar's position, for apps that measure the taskbar.
pub fn place(r: RECT) {
    let h = WINDOW.load(Ordering::Relaxed);
    if h > 0 {
        unsafe {
            let _ = SetWindowPos(HWND(h as _), None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
}

thread_local!(static MSG_ID: Cell<u32> = const { Cell::new(0) });

unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, w, l)
}

unsafe fn pass_on(m: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
    let mut answer = 0usize;
    let sent = SendMessageTimeoutW(explorers()?, m, w, l, SMTO_ABORTIFHUNG, 3000, Some(&mut answer));
    (sent.0 != 0).then_some(answer as isize)
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_COPYDATA if l.0 != 0 => {
            let c = &*(l.0 as *const COPYDATASTRUCT);
            let data: &[u8] = if c.lpData.is_null() { &[] } else { std::slice::from_raw_parts(c.lpData as *const u8, c.cbData as usize) };
            if c.dwData == 3 {
                if let Some(p) = place_of(data) {
                    return LRESULT(p);
                }
            }
            // Read it first: the app may destroy its icon once it has an answer.
            let change = (c.dwData == 1).then(|| parse(data, |i| Icon::from_handle(HICON(i as *mut c_void)))).flatten();
            let answer = pass_on(m, w, l);
            if let Some(change) = change {
                let p = Box::into_raw(Box::new(change));
                if PostMessageW(Some(HWND(BAR.load(Ordering::Relaxed) as _)), MSG_ID.get(), WPARAM(0), LPARAM(p as isize)).is_err() {
                    drop(Box::from_raw(p));
                }
                // Explorer refuses icons it already has; the app needn't know.
                return LRESULT(1);
            }
            LRESULT(answer.unwrap_or(0))
        }
        STOP => {
            let _ = DestroyWindow(h);
            LRESULT(0)
        }
        // Other requests meant for the taskbar, such as "show the desktop".
        WM_COMMAND | WM_SYSCOMMAND | WM_CLOSE | WM_USER..=0x7fff => LRESULT(pass_on(m, w, l).unwrap_or(0)),
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

/// An app asks where its icon is: 1 = top left corner, 2 = bottom right.
fn place_of(data: &[u8]) -> Option<isize> {
    let int = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let (corner, key) = (int(4)?, Key::Number(int(16)? as i32 as isize, int(20)?));
    let places = PLACES.lock().ok()?;
    let r = places.iter().find(|p| p.0 == key)?.1;
    let (x, y) = match corner {
        1 => (r.left, r.top),
        2 => (r.right, r.bottom),
        _ => return None,
    };
    Some((x as u16 as isize) | (y as u16 as isize) << 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(what: u32, flags: u32, tip: &str) -> Vec<u8> {
        let mut d = vec![0u8; 8 + 956];
        let mut put = |at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(0, 0x3475_3423);
        put(4, what);
        put(8, 956);
        put(12, 0x1234);
        put(16, 7);
        put(20, flags);
        put(24, 0x8001);
        put(28, 99);
        put(8 + 800, 4);
        for (i, u) in tip.encode_utf16().enumerate() {
            d[32 + i * 2..34 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        d
    }

    fn icon(_: usize) -> Option<Icon> {
        Some(Icon { w: 1, h: 1, px: vec![!0] })
    }

    #[test]
    fn follows_an_icon_from_start_to_finish() {
        let mut list = vec![];
        assert!(apply(&mut list, parse(&message(ADD, 7, "Сайн уу"), icon).unwrap()));
        assert_eq!((list.len(), list[0].tip.as_str(), list[0].message, list[0].number), (1, "Сайн уу", 0x8001, 7));
        apply(&mut list, parse(&message(SET_VERSION, 0, ""), icon).unwrap());
        assert_eq!(list[0].version, 4);
        apply(&mut list, parse(&message(MODIFY, 4, "new"), icon).unwrap());
        assert_eq!((list.len(), list[0].tip.as_str(), list[0].is_shown()), (1, "new", true));
        assert!(apply(&mut list, parse(&message(DELETE, 0, ""), icon).unwrap()) && list.is_empty());
    }

    #[test]
    fn ignores_nonsense() {
        assert!(parse(&[], icon).is_none());
        assert!(parse(&[1; 20], icon).is_none());
        assert!(parse(&message(ADD, 7, "x")[..30], icon).is_some_and(|c| c.icon.is_none()));
    }
}

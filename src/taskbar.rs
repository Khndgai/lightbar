//! Standing in for the Windows taskbar: hiding it, and making sure it always
//! comes back.
use std::{
    cell::Cell,
    os::windows::process::CommandExt,
    process::Command,
    sync::atomic::{AtomicBool, AtomicIsize, Ordering},
    time::Duration,
};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        System::Threading::*,
        UI::{Accessibility::*, Shell::*, WindowsAndMessaging::*},
    },
};

use crate::{apps, tray};

static HIDDEN: AtomicBool = AtomicBool::new(false);
/// The last ordinary window in front, before any start menu.
static FRONT: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static GUARDED: Cell<bool> = const { Cell::new(false) };
    static WATCH: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
    static FRONTS: Cell<bool> = const { Cell::new(false) };
}

fn windows_bar() -> Option<HWND> {
    tray::explorers()
}

/// Other monitors have a taskbar of their own.
fn others() -> Vec<HWND> {
    let (mut all, mut last) = (vec![], None);
    while let Ok(h) = unsafe { FindWindowExW(None, last, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) } {
        all.push(h);
        last = Some(h);
    }
    all
}

fn put_away(h: HWND) {
    unsafe {
        if IsWindowVisible(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_HIDE);
        }
    }
}

/// How the taskbar was set up before we touched it.
fn saved() -> std::path::PathBuf {
    apps::data_dir().join("taskbar.txt")
}

fn message(bar: HWND, what: u32, state: u32) -> u32 {
    let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: bar, lParam: LPARAM(state as isize), ..Default::default() };
    unsafe { SHAppBarMessage(what, &mut d) as u32 }
}

pub fn is_hidden() -> bool {
    HIDDEN.load(Ordering::Relaxed)
}

/// Hide the Windows taskbar and give its space back. Safe to call again, for
/// example after Explorer restarts.
pub fn hide() {
    let Some(bar) = windows_bar() else { return };
    if !start_guard() {
        return; // nothing would bring it back after a crash, so leave it alone
    }
    if !saved().exists() {
        let _ = std::fs::create_dir_all(apps::data_dir());
        if std::fs::write(saved(), message(bar, ABM_GETSTATE, 0).to_string()).is_err() {
            return;
        }
    }
    HIDDEN.store(true, Ordering::Relaxed);
    // In auto-hide mode it doesn't reserve a strip of the screen.
    message(bar, ABM_SETSTATE, ABS_AUTOHIDE);
    unsafe {
        let _ = ShowWindowAsync(bar, SW_HIDE);
        others().into_iter().for_each(put_away);
        // Explorer sometimes shows it again by itself; Windows tells us when.
        if let Some(old) = WATCH.take() {
            let _ = UnhookWinEvent(old);
        }
        let mut process = 0;
        let thread = GetWindowThreadProcessId(bar, Some(&mut process));
        let hook = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), process, thread, WINEVENT_OUTOFCONTEXT);
        WATCH.set((!hook.is_invalid()).then_some(hook));
        if !FRONTS.replace(true) {
            let on = (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND);
            SetWinEventHook(on.0, on.1, None, Some(on_front), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        }
    }
}

unsafe extern "system" fn on_show(_: HWINEVENTHOOK, _: u32, h: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object == OBJID_WINDOW.0 && is_hidden() && (windows_bar() == Some(h) || others().contains(&h)) {
        let _ = ShowWindowAsync(h, SW_HIDE);
    }
}

/// Is this Windows' own start menu?
fn is_start_menu(h: HWND) -> bool {
    apps::program_of(h).is_some_and(|p| p.to_lowercase().ends_with("\\startmenuexperiencehost.exe"))
}

// Key presses are kept from us while a program run as administrator is in
// front, so Windows' start menu can still open. Put ours in its place; it
// closes by itself once it isn't in front any more.
unsafe extern "system" fn on_front(_: HWINEVENTHOOK, _: u32, h: HWND, _: i32, _: i32, _: u32, _: u32) {
    in_front(h);
}

/// The same check now and then, in case Windows didn't tell us.
pub fn check_front() {
    in_front(unsafe { GetForegroundWindow() });
}

fn in_front(h: HWND) {
    if !is_hidden() || h.is_invalid() {
        return;
    }
    if !is_start_menu(h) {
        FRONT.store(h.0 as isize, Ordering::Relaxed);
    } else if crate::winkey::ON.load(Ordering::Relaxed) {
        keep_hidden();
        crate::open_menu();
    }
}

/// The window to go back to after our menu: the one in front, or the one that
/// was there before Windows' start menu got in the way.
pub fn window_in_use() -> HWND {
    let now = unsafe { GetForegroundWindow() };
    if is_start_menu(now) { HWND(FRONT.load(Ordering::Relaxed) as _) } else { now }
}

/// A second line of defence behind `on_show`; costs next to nothing.
pub fn keep_hidden() {
    if is_hidden() {
        tray::stay_in_front();
        windows_bar().into_iter().chain(others()).for_each(put_away);
    }
}

/// Bring the Windows taskbar back exactly as it was.
pub fn restore() {
    HIDDEN.store(false, Ordering::Relaxed);
    let Some(bar) = windows_bar() else { return };
    unsafe {
        for h in std::iter::once(bar).chain(others()) {
            let _ = ShowWindowAsync(h, SW_SHOWNA);
        }
    }
    if let Ok(state) = std::fs::read_to_string(saved()) {
        message(bar, ABM_SETSTATE, state.trim().parse().unwrap_or(0));
        let _ = std::fs::remove_file(saved());
    }
}

// ---------- the safety net ----------

/// A tiny second copy of this program that does nothing but wait for the first
/// one to end, however that happens, and then restores the taskbar.
fn start_guard() -> bool {
    if GUARDED.get() {
        return true;
    }
    const DETACHED: u32 = 0x0000_0008;
    let ok = std::env::current_exe()
        .and_then(|exe| Command::new(exe).args(["--guard", &std::process::id().to_string()]).creation_flags(DETACHED).spawn())
        .is_ok();
    GUARDED.set(ok);
    ok
}

pub fn guard(process: u32) {
    let (began, mut code) = (std::time::Instant::now(), 0);
    unsafe {
        if let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, process) {
            WaitForSingleObject(p, INFINITE);
            let _ = GetExitCodeProcess(p, &mut code);
            let _ = CloseHandle(p);
        }
        // During an update the next version is already waiting to take over.
        if let Ok(m) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("LightBar.SingleInstance")) {
            let _ = CloseHandle(m);
            std::thread::sleep(Duration::from_secs(10));
            if FindWindowW(w!("LightBarWindow"), PCWSTR::null()).is_ok() {
                return;
            }
        }
    }
    restore();
    // It crashed (rather than being closed): start it again, unless it keeps
    // doing so.
    if code >= 0xC000_0000 && began.elapsed().as_secs() > 60 {
        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe).spawn();
        }
    }
}

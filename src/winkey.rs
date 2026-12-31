//! Pressing the Windows key on its own, or Ctrl+Esc, opens LightBar's menu, in
//! games too. Shortcuts such as
//! Win+E are left alone. The volume keys are ours too while LightBar shows its
//! own volume slider. Runs on its own thread so typing is never held up.
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};

use windows::Win32::{
    Foundation::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::install::BUSY;

pub static ON: AtomicBool = AtomicBool::new(true);
/// Whether the volume keys go to LightBar.
pub static VOLUME: AtomicBool = AtomicBool::new(false);
/// Bits for the volume keys (and Esc) whose press we took, so we take the release too.
static TAKEN: AtomicIsize = AtomicIsize::new(0);
static BAR: AtomicIsize = AtomicIsize::new(0);
static DOWN: AtomicBool = AtomicBool::new(false);
static ALONE: AtomicBool = AtomicBool::new(false);
static MESSAGE: AtomicIsize = AtomicIsize::new(0);

/// `msg` is posted to the bar on each press: 0 for the Windows key, or the
/// code of a volume key.
pub fn start(bar: HWND, msg: u32) {
    BAR.store(bar.0 as isize, Relaxed);
    MESSAGE.store(msg as isize, Relaxed);
    std::thread::spawn(|| unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let Ok(_hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(inst.into()), 0) else { return };
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {}
    });
}

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if take_volume(k.vkCode as u16, !k.flags.contains(LLKHF_UP)) {
            return LRESULT(1);
        }
        if take_escape(k.vkCode as u16, !k.flags.contains(LLKHF_UP), held(VK_CONTROL) && !held(VK_SHIFT) && !held(VK_MENU)) {
            return LRESULT(1);
        }
        if !k.flags.contains(LLKHF_INJECTED) {
            let plain = !held(VK_CONTROL) && !held(VK_MENU);
            let shift = held(VK_SHIFT);
            match shortcut(k.vkCode as u16, !k.flags.contains(LLKHF_UP), plain, shift) {
                Taken::No => {}
                Taken::Again => return LRESULT(1),
                Taken::First => {
                    // As below: Windows needs to see some key with the Windows key.
                    let key = |flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xE8), dwFlags: flags, ..Default::default() } } };
                    SendInput(&[key(Default::default()), key(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
                    let _ = PostMessageW(Some(HWND(BAR.load(Relaxed) as _)), MESSAGE.load(Relaxed) as u32, WPARAM(k.vkCode as usize), LPARAM(shift as isize));
                    return LRESULT(1);
                }
            }
        }
        // Skip presses made by programs, our own included.
        if !k.flags.contains(LLKHF_INJECTED) && pressed(k.vkCode as u16, !k.flags.contains(LLKHF_UP)) {
            // Windows must not see the key go down and up with nothing in
            // between, or it opens its own menu. Slip in a key that does
            // nothing, then let go of the Windows key ourselves.
            let key = |vk: u16, flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: flags, ..Default::default() } },
            };
            let all = [key(0xE8, Default::default()), key(0xE8, KEYEVENTF_KEYUP), key(k.vkCode as u16, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY)];
            if SendInput(&all, size_of::<INPUT>() as i32) == 3 {
                let _ = PostMessageW(Some(HWND(BAR.load(Relaxed) as _)), MESSAGE.load(Relaxed) as u32, WPARAM(0), LPARAM(0));
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

fn held(k: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(k.0 as i32) < 0 }
}

#[derive(PartialEq, Debug)]
enum Taken {
    No,
    First,
    Again,
}

/// Windows key + 1 to 9 for the apps on the bar (with Shift: a new window),
/// and Windows key + S to search.
fn shortcut(vk: u16, down: bool, plain: bool, shift: bool) -> Taken {
    let bit = match vk {
        0x31..=0x39 => 1 << (vk - 0x31 + 4),
        0x53 => 1 << 13,
        _ => return Taken::No,
    };
    if !down {
        return if TAKEN.fetch_and(!bit, Relaxed) & bit != 0 { Taken::Again } else { Taken::No };
    }
    if TAKEN.load(Relaxed) & bit != 0 {
        return Taken::Again;
    }
    // Windows key + Shift + S is for screenshots.
    if !DOWN.load(Relaxed) || !ON.load(Relaxed) || !plain || (vk == 0x53 && shift) {
        return Taken::No;
    }
    TAKEN.fetch_or(bit, Relaxed);
    ALONE.store(false, Relaxed);
    Taken::First
}

/// Ctrl+Esc is the other way to open the start menu.
fn take_escape(vk: u16, down: bool, with_ctrl: bool) -> bool {
    const BIT: isize = 8;
    if vk != VK_ESCAPE.0 {
        return false;
    }
    if !down {
        return TAKEN.fetch_and(!BIT, Relaxed) & BIT != 0;
    }
    let holding = TAKEN.load(Relaxed) & BIT != 0;
    if !holding && !(with_ctrl && ON.load(Relaxed)) {
        return false;
    }
    if !holding {
        TAKEN.fetch_or(BIT, Relaxed);
        unsafe {
            let _ = PostMessageW(Some(HWND(BAR.load(Relaxed) as _)), MESSAGE.load(Relaxed) as u32, WPARAM(0), LPARAM(0));
        }
    }
    true
}

/// Volume keys: pass them to the bar, and keep them from Windows. Not during a
/// full-screen game, where the bar can't be seen.
fn take_volume(vk: u16, down: bool) -> bool {
    let Some(i) = [VK_VOLUME_MUTE, VK_VOLUME_DOWN, VK_VOLUME_UP].iter().position(|k| k.0 == vk) else { return false };
    let bit = 1 << i;
    if !down {
        return TAKEN.fetch_and(!bit, Relaxed) & bit != 0;
    }
    if !VOLUME.load(Relaxed) || BUSY.load(Relaxed) {
        return false;
    }
    ALONE.store(false, Relaxed);
    let held = TAKEN.fetch_or(bit, Relaxed) & bit != 0;
    if !held || vk != VK_VOLUME_MUTE.0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(BAR.load(Relaxed) as _)), MESSAGE.load(Relaxed) as u32, WPARAM(vk as usize), LPARAM(0));
        }
    }
    true
}

/// Follow the keys. True when the Windows key was pressed and released alone.
fn pressed(vk: u16, down: bool) -> bool {
    let win = vk == VK_LWIN.0 || vk == VK_RWIN.0;
    match (win, down) {
        (true, true) => {
            if !DOWN.swap(true, Relaxed) {
                ALONE.store(true, Relaxed);
            }
            false
        }
        (true, false) => {
            DOWN.store(false, Relaxed);
            ALONE.swap(false, Relaxed) && ON.load(Relaxed)
        }
        (false, true) => {
            ALONE.store(false, Relaxed);
            false
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The tests share the key states.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[test]
    fn volume_keys_only_when_wanted() {
        let up = VK_VOLUME_UP.0;
        assert!(!take_volume(up, true) && !take_volume(up, false) && !take_volume(0x41, true));
        VOLUME.store(true, Relaxed);
        assert!(take_volume(up, true) && take_volume(up, true));
        VOLUME.store(false, Relaxed);
        assert!(take_volume(up, false) && !take_volume(up, false)); // Windows never sees half a press
    }
    #[test]
    fn ctrl_escape_is_ours_and_escape_is_not() {
        let e = VK_ESCAPE.0;
        assert!(!take_escape(e, true, false) && !take_escape(e, false, false)); // games need plain Esc
        assert!(take_escape(e, true, true) && take_escape(e, true, true)); // held down
        assert!(take_escape(e, false, false) && !take_escape(e, false, true));
        assert!(!take_escape(0x41, true, true));
    }
    #[test]
    fn number_shortcuts() {
        let _one = ONE.lock();
        let one = 0x31;
        assert_eq!(shortcut(one, true, true, false), Taken::No); // just typing
        assert_eq!(shortcut(one, false, true, false), Taken::No);
        DOWN.store(true, Relaxed);
        assert_eq!(shortcut(one, true, true, false), Taken::First);
        assert_eq!(shortcut(one, true, true, false), Taken::Again);
        DOWN.store(false, Relaxed);
        assert_eq!(shortcut(one, false, true, false), Taken::Again); // the release belongs to it
        DOWN.store(true, Relaxed);
        assert_eq!(shortcut(0x53, true, true, true), Taken::No); // screenshots stay
        assert_eq!(shortcut(one, true, false, false), Taken::No); // Ctrl or Alt too
        DOWN.store(false, Relaxed);
    }
    #[test]
    fn only_a_lone_press_counts() {
        let _one = ONE.lock();
        let (w, e) = (VK_LWIN.0, 0x45);
        assert!(!pressed(w, true) && pressed(w, false));
        assert!(!pressed(w, true) && !pressed(w, true) && pressed(w, false)); // held down
        assert!(!pressed(w, true) && !pressed(e, true) && !pressed(e, false) && !pressed(w, false)); // Win+E
        assert!(!pressed(w, true) && pressed(w, false));
    }
}

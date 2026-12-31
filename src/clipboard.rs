//! Clipboard history: the last pieces of text copied. Kept in memory only,
//! never written to disk, and gone when the bar closes.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

use windows::{
    core::w,
    Win32::{
        Foundation::*,
        System::{DataExchange::*, Memory::*},
    },
};

const MOST: usize = 25;
const LONGEST: usize = 100_000;
const TEXT: u32 = 13; // CF_UNICODETEXT

pub static ON: AtomicBool = AtomicBool::new(true);
static CLIPS: Mutex<(u32, Vec<Clip>)> = Mutex::new((0, Vec::new()));

pub struct Clip {
    id: u32,
    text: String,
}

/// Call when the clipboard changed. False means it was busy: try again soon.
pub fn read(hwnd: HWND) -> bool {
    if !ON.load(Ordering::Relaxed) {
        return true;
    }
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let text = if is_private() { None } else { current() };
        let _ = CloseClipboard();
        if let (Some(text), Ok(mut c)) = (text, CLIPS.lock()) {
            add(&mut c, text);
        }
    }
    true
}

fn add((next, clips): &mut (u32, Vec<Clip>), text: String) {
    if text.trim().is_empty() || text.len() > LONGEST {
        return;
    }
    // Copying something again just moves it to the top.
    clips.retain(|c| c.text != text);
    *next += 1;
    clips.insert(0, Clip { id: *next, text });
    clips.truncate(MOST);
}

/// Password managers mark what they copy as not to be remembered.
unsafe fn is_private() -> bool {
    let has = |name| IsClipboardFormatAvailable(RegisterClipboardFormatW(name)).is_ok();
    if has(w!("ExcludeClipboardContentFromMonitorProcessing")) || has(w!("Clipboard Viewer Ignore")) {
        return true;
    }
    let format = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
    GetClipboardData(format).is_ok_and(|h| {
        let h = HGLOBAL(h.0);
        let p = GlobalLock(h) as *const u32;
        let no = !p.is_null() && GlobalSize(h) >= 4 && *p == 0;
        let _ = GlobalUnlock(h);
        no
    })
}

unsafe fn current() -> Option<String> {
    let h = HGLOBAL(GetClipboardData(TEXT).ok()?.0);
    let p = GlobalLock(h) as *const u16;
    if p.is_null() {
        return None;
    }
    let all = std::slice::from_raw_parts(p, GlobalSize(h) / 2);
    let n = all.iter().position(|c| *c == 0).unwrap_or(all.len());
    let text = String::from_utf16_lossy(&all[..n]);
    let _ = GlobalUnlock(h);
    Some(text)
}

/// (id, one-line summary), newest first.
pub fn list() -> Vec<(u32, String)> {
    let Ok(c) = CLIPS.lock() else { return vec![] };
    c.1.iter().map(|c| (c.id, summary(&c.text))).collect()
}

fn summary(text: &str) -> String {
    let start: String = text.trim_start().chars().take(300).collect();
    start.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect()
}

/// Those containing `q`, anywhere in their text.
pub fn search(q: &str) -> Vec<(u32, String)> {
    let Ok(c) = CLIPS.lock() else { return vec![] };
    c.1.iter().filter(|c| c.text.to_lowercase().contains(q)).map(|c| (c.id, summary(&c.text))).collect()
}

/// Put an old one back on the clipboard.
pub fn copy(hwnd: HWND, id: u32) -> bool {
    let Some(text) = CLIPS.lock().ok().and_then(|c| c.1.iter().find(|c| c.id == id).map(|c| c.text.clone())) else {
        return false;
    };
    put(hwnd, &text)
}

/// The text that is on the clipboard now.
pub fn text(hwnd: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let t = current();
        let _ = CloseClipboard();
        t
    }
}

pub fn put(hwnd: HWND, text: &str) -> bool {
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let done = (|| {
            EmptyClipboard().ok()?;
            let h = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2).ok()?;
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
            let _ = GlobalUnlock(h);
            SetClipboardData(TEXT, Some(HANDLE(h.0))).ok() // Windows owns it now
        })()
        .is_some();
        let _ = CloseClipboard();
        done
    }
}

pub fn remove(id: u32) {
    if let Ok(mut c) = CLIPS.lock() {
        c.1.retain(|c| c.id != id);
    }
}

pub fn clear() {
    if let Ok(mut c) = CLIPS.lock() {
        c.1.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn newest_first_without_repeats() {
        let mut c = (0, Vec::new());
        for t in ["a", "b", "a", "  ", "c\n  d"] {
            add(&mut c, t.into());
        }
        assert_eq!(c.1.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["c\n  d", "a", "b"]);
        assert_eq!(summary(&c.1[0].text), "c d");
        for i in 0..40 {
            add(&mut c, i.to_string());
        }
        assert_eq!(c.1.len(), MOST);
    }
}

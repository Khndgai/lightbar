//! What the start menu's home page remembers and looks up: your name and
//! pictures, notes, and which apps you use most.
use std::path::PathBuf;

use windows::{
    core::{w, PWSTR},
    Win32::{Foundation::*, System::{Registry::*, SystemInformation::GetLocalTime}},
};

use crate::apps::{self, Icon};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Card {
    Player,
    Recent,
    Used,
    Notes,
}

pub const CARDS: [(Card, &str); 4] = [(Card::Player, "Now playing"), (Card::Recent, "Jump back in"), (Card::Used, "Most used"), (Card::Notes, "Notes")];

#[derive(Default)]
pub struct Prefs {
    /// Empty: work it out from the Windows account.
    pub name: String,
    pub hidden: Vec<Card>,
}

impl Prefs {
    pub fn load() -> Self {
        let text = std::fs::read_to_string(apps::data_dir().join("home.txt")).unwrap_or_default();
        let find = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("").to_string();
        let hidden = find("hide=");
        let hidden = CARDS.iter().filter(|c| hidden.split(',').any(|h| h == c.1)).map(|c| c.0).collect();
        Prefs { name: find("name="), hidden }
    }

    pub fn save(&self) {
        let hidden: Vec<&str> = CARDS.iter().filter(|c| self.hidden.contains(&c.0)).map(|c| c.1).collect();
        write("home.txt", format!("name={}\nhide={}\n", self.name, hidden.join(",")).as_bytes());
    }

    pub fn shows(&self, c: Card) -> bool {
        !self.hidden.contains(&c)
    }
}

/// Written next to the old file first, so a crash can't leave half a file.
fn write(name: &str, data: &[u8]) -> bool {
    let to = apps::data_dir().join(name);
    let new = to.with_extension("new");
    std::fs::write(&new, data).and_then(|_| std::fs::rename(&new, &to)).is_ok()
}

/// "Sam Smith" and "SamSmith" are both Sam.
pub fn first_name(full: &str) -> String {
    let word = full.split_whitespace().next().unwrap_or("");
    let chars: Vec<char> = word.chars().collect();
    let end = (2..chars.len()).find(|i| chars[*i].is_uppercase() && chars[*i - 1].is_lowercase()).unwrap_or(chars.len());
    chars[..end].iter().collect()
}

pub fn greeting() -> &'static str {
    match unsafe { GetLocalTime() }.wHour {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    }
}

/// "just now", "5 min", "3 h", "yesterday", "4 days".
pub fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min", secs / 60),
        3600..=86_399 => format!("{} h", secs / 3600),
        86_400..=172_799 => "yesterday".into(),
        _ => format!("{} days", secs / 86_400),
    }
}

// ---------- notes ----------

#[derive(Clone, PartialEq, Debug)]
pub struct Note {
    pub text: String,
    pub done: bool,
}

pub const MOST_NOTES: usize = 50;

pub fn load_notes() -> Vec<Note> {
    read_notes(&std::fs::read_to_string(apps::data_dir().join("notes.txt")).unwrap_or_default())
}

/// One per line: "- buy milk", or "x buy milk" once it is done.
fn read_notes(text: &str) -> Vec<Note> {
    text.lines()
        .filter_map(|l| {
            let (mark, text) = l.trim().split_once(' ')?;
            (matches!(mark, "-" | "x") && !text.is_empty()).then(|| Note { text: text.into(), done: mark == "x" })
        })
        .collect()
}

fn notes_text(notes: &[Note]) -> String {
    notes.iter().map(|n| format!("{} {}\n", if n.done { "x" } else { "-" }, n.text)).collect()
}

pub fn save_notes(notes: &[Note]) -> bool {
    write("notes.txt", notes_text(notes).as_bytes())
}

// ---------- pictures ----------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Pic {
    Face,
    SmallFace,
    Banner,
}

fn pic_file(p: Pic) -> PathBuf {
    apps::data_dir().join(if p == Pic::Banner { "banner.img" } else { "face.img" })
}

pub fn has_picture(p: Pic) -> bool {
    pic_file(p).is_file()
}

/// Keep a copy, so the original can be moved or deleted. Returns false if it
/// isn't a picture Windows can open.
pub fn set_picture(p: Pic, path: &str) -> bool {
    let Ok(data) = std::fs::read(path) else { return false };
    let name = if p == Pic::Banner { "banner.img" } else { "face.img" };
    Icon::picture(&data, 32, 32, 0.0).is_some() && write(name, &data)
}

pub fn remove_picture(p: Pic) {
    let _ = std::fs::remove_file(pic_file(p));
}

pub fn load_picture(p: Pic, w: i32, h: i32, radius: f32) -> Option<Icon> {
    let mut icon = Icon::picture(&std::fs::read(pic_file(p)).ok()?, w, h, radius)?;
    if p == Pic::Banner {
        // Darker towards the left, where the words are.
        for (i, px) in icon.px.iter_mut().enumerate() {
            let x = (i as i32 % w) as f32 / w as f32;
            let k = (256.0 * (0.36 + 0.52 * ((x - 0.3) / 0.6).clamp(0.0, 1.0))) as u32;
            let f = |s: u32| (*px >> s & 255) * k >> 8;
            *px = *px & 0xFF00_0000 | f(16) << 16 | f(8) << 8 | f(0);
        }
    }
    Some(icon)
}

// ---------- most used apps ----------

/// How much an app was used, by the name Windows' app list has for it.
#[derive(Clone, PartialEq, Debug)]
pub struct Usage {
    pub id: String, // lower case
    pub score: f32,
    pub last: Option<u64>, // seconds since it was last started
}

/// Windows counts this for its own start menu; it stays on this PC. Empty if
/// that is switched off in Settings > Personalization > Start.
pub fn usage() -> Vec<Usage> {
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        let path = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\UserAssist\\{CEBFF5CD-ACE2-4F4F-9178-9926F41749EA}\\Count");
        if RegOpenKeyExW(HKEY_CURRENT_USER, path, None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return out;
        }
        let now = windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime();
        let now = (now.dwHighDateTime as u64) << 32 | now.dwLowDateTime as u64;
        for i in 0..5000 {
            let (mut name, mut n) = ([0u16; 600], 600u32);
            let (mut data, mut size) = ([0u8; 128], 128u32);
            match RegEnumValueW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, Some(data.as_mut_ptr()), Some(&mut size)) {
                ERROR_SUCCESS => out.extend(read_usage(&String::from_utf16_lossy(&name[..n as usize]), &data[..size as usize], now)),
                ERROR_MORE_DATA => {}
                _ => break,
            }
        }
        let _ = RegCloseKey(key);
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out
}

/// Names are stored with every letter moved 13 places.
fn read_usage(name: &str, data: &[u8], now: u64) -> Option<Usage> {
    if data.len() != 72 {
        return None;
    }
    let num = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
    let (runs, ms, last) = (num(4), num(12), u64::from_le_bytes(data[60..68].try_into().unwrap()));
    let id: String = name
        .chars()
        .map(|c| match c {
            'a'..='z' => ((c as u8 - b'a' + 13) % 26 + b'a') as char,
            'A'..='Z' => ((c as u8 - b'A' + 13) % 26 + b'a') as char,
            c => c,
        })
        .collect();
    let last = (last > 0 && last <= now).then(|| (now - last) / 10_000_000);
    // Minutes in front, plus a little for every start. Old habits fade.
    let days = last.unwrap_or(30 * 86_400) as f32 / 86_400.0;
    let score = (ms as f32 / 60_000.0 + runs as f32 * 3.0) / (1.0 + days / 14.0);
    (score > 1.0).then_some(Usage { id, score, last })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_notes_and_times() {
        assert_eq!(first_name("AlexMorgan"), "Alex");
        assert_eq!(first_name("Sam Smith"), "Sam");
        assert_eq!((first_name("USER"), first_name("bold"), first_name("")), ("USER".into(), "bold".into(), "".into()));
        let notes = vec![Note { text: "buy milk".into(), done: false }, Note { text: "- call x".into(), done: true }];
        assert_eq!(read_notes(&notes_text(&notes)), notes);
        assert_eq!(read_notes("junk\n\n- \n"), vec![]);
        assert_eq!((ago(5), ago(125), ago(7300), ago(90_000), ago(300_000)), ("just now".into(), "2 min".into(), "2 h".into(), "yesterday".into(), "3 days".into()));
    }

    #[test]
    fn usage_is_read_and_recent_use_counts_more() {
        let now = 134_000_000_000_000_000u64;
        let make = |ms: u32, days: u64| {
            let mut d = [0u8; 72];
            d[4..8].copy_from_slice(&2u32.to_le_bytes());
            d[12..16].copy_from_slice(&ms.to_le_bytes());
            d[60..68].copy_from_slice(&(now - days * 864_000_000_000).to_le_bytes());
            d
        };
        let u = read_usage("Zvpebfbsg.Jvaqbjf.Rkcybere", &make(600_000, 0), now).unwrap();
        assert_eq!((u.id.as_str(), u.score, u.last), ("microsoft.windows.explorer", 16.0, Some(0)));
        assert!(read_usage("N", &make(600_000, 60), now).unwrap().score < 5.0);
        assert_eq!(read_usage("N", &[0; 16], now), None);
    }
}

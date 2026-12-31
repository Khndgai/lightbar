//! What the search box can find besides apps: sums, files, Windows' settings,
//! commands, web pages and programs to run.
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{channel, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};

use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{Foundation::*, Storage::FileSystem::*, UI::WindowsAndMessaging::PostMessageW},
};

use crate::categories::rank;

// ---------- sums ----------

struct Sum<'a> {
    s: &'a [u8],
    i: usize,
    steps: u32, // something to work out, or it is just a number
    depth: u32,
}

impl Sum<'_> {
    fn peek(&mut self) -> u8 {
        while self.s.get(self.i) == Some(&b' ') {
            self.i += 1;
        }
        self.s.get(self.i).copied().unwrap_or(0)
    }

    fn eat(&mut self, c: u8) -> bool {
        let yes = self.peek() == c;
        self.i += yes as usize;
        yes
    }

    fn add(&mut self) -> Option<f64> {
        let mut v = self.times()?.0;
        loop {
            let sign = match self.peek() {
                b'+' => 1.0,
                b'-' => -1.0,
                _ => return Some(v),
            };
            self.i += 1;
            self.steps += 1;
            // "200 + 10%" adds ten percent of 200, as on a calculator.
            let (n, percent) = self.times()?;
            v += sign * if percent { v * n } else { n };
        }
    }

    /// Also says whether it was nothing but a percentage.
    fn times(&mut self) -> Option<(f64, bool)> {
        let (mut v, mut percent) = self.power()?;
        loop {
            let c = self.peek();
            if !matches!(c, b'*' | b'/') {
                return Some((v, percent));
            }
            self.i += 1;
            self.steps += 1;
            percent = false;
            let n = self.power()?.0;
            v = if c == b'*' { v * n } else { v / n };
        }
    }

    fn power(&mut self) -> Option<(f64, bool)> {
        if self.eat(b'-') {
            let (v, p) = self.power()?;
            return Some((-v, p));
        }
        let mut v = self.value()?;
        let percent = self.eat(b'%');
        if percent {
            self.steps += 1;
            v /= 100.0;
        }
        if self.eat(b'^') {
            self.steps += 1;
            v = v.powf(self.power()?.0);
            return Some((v, false));
        }
        Some((v, percent))
    }

    fn value(&mut self) -> Option<f64> {
        let root = self.s[self.i..].starts_with(b"sqrt");
        if root {
            self.i += 4;
            self.steps += 1;
        }
        let v = if self.eat(b'(') {
            self.depth += 1;
            if self.depth > 20 {
                return None;
            }
            let v = self.add()?;
            let _ = self.eat(b')'); // forgive a missing one while typing
            v
        } else {
            self.peek();
            let from = self.i;
            while self.s.get(self.i).is_some_and(|c| c.is_ascii_digit() || *c == b'.') {
                self.i += 1;
            }
            std::str::from_utf8(&self.s[from..self.i]).ok()?.parse().ok()?
        };
        Some(if root { v.sqrt() } else { v })
    }
}

/// "12*3+4", "20% of 50", "(2+3)^2" and so on.
pub fn sum(q: &str) -> Option<String> {
    let mut s = q.trim().trim_end_matches('=').to_lowercase().replace(" of ", "*").replace(['\u{d7}', '\u{b7}'], "*").replace(['\u{f7}', ':'], "/").replace(',', "");
    // An x between numbers means times.
    if s.chars().any(|c| c == 'x') && s.chars().all(|c| !c.is_alphabetic() || c == 'x') {
        s = s.replace('x', "*");
    }
    if !s.is_ascii() {
        return None;
    }
    let mut p = Sum { s: s.as_bytes(), i: 0, steps: 0, depth: 0 };
    let v = p.add()?;
    (p.peek() == 0 && p.steps > 0 && v.is_finite()).then(|| neat(v))
}

/// At most ten digits, without a tail of zeros.
fn neat(v: f64) -> String {
    let whole = v.abs().max(1.0).log10() as usize;
    let s = format!("{v:.*}", 9usize.saturating_sub(whole));
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { &s };
    if s == "-0" { "0".into() } else { s.into() }
}

/// "5 km in miles", "70 kg to lb", "20 c in f".
pub fn convert(q: &str) -> Option<String> {
    const UNITS: &[(&str, u8, f64)] = &[
        ("mm", 0, 0.001), ("cm", 0, 0.01), ("m", 0, 1.0), ("meters", 0, 1.0), ("km", 0, 1000.0), ("in", 0, 0.0254), ("inch", 0, 0.0254), ("inches", 0, 0.0254),
        ("ft", 0, 0.3048), ("feet", 0, 0.3048), ("yd", 0, 0.9144), ("mi", 0, 1609.344), ("mile", 0, 1609.344), ("miles", 0, 1609.344),
        ("g", 1, 0.001), ("kg", 1, 1.0), ("oz", 1, 0.028349523125), ("lb", 1, 0.45359237), ("lbs", 1, 0.45359237), ("pounds", 1, 0.45359237),
        ("ml", 2, 0.001), ("l", 2, 1.0), ("liters", 2, 1.0), ("gal", 2, 3.785411784), ("gallons", 2, 3.785411784), ("cup", 2, 0.2365882365), ("cups", 2, 0.2365882365),
        ("kb", 3, 1.0), ("mb", 3, 1024.0), ("gb", 3, 1048576.0), ("tb", 3, 1073741824.0),
        ("s", 4, 1.0), ("sec", 4, 1.0), ("min", 4, 60.0), ("h", 4, 3600.0), ("hours", 4, 3600.0), ("days", 4, 86400.0),
        ("km/h", 5, 1.0), ("kmh", 5, 1.0), ("mph", 5, 1.609344), ("c", 6, 0.0), ("f", 6, 0.0),
    ];
    let q = q.trim().to_lowercase().replace('\u{b0}', "");
    let split = q.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == ' '))?;
    let n: f64 = q[..split].trim().parse().ok()?;
    let words: Vec<&str> = q[split..].split_whitespace().collect();
    let [from, "in" | "to", to] = words[..] else { return None };
    let unit = |name: &str| UNITS.iter().find(|u| u.0 == name);
    let (a, b) = (unit(from)?, unit(to)?);
    if a.1 != b.1 {
        return None;
    }
    let v = match (from, to) {
        ("c", "f") => n * 1.8 + 32.0,
        ("f", "c") => (n - 32.0) / 1.8,
        _ => n * a.2 / b.2,
    };
    let v = (v * 1e4).round() / 1e4;
    Some(format!("{} {}", neat(v), if b.1 == 6 { to.to_uppercase() } else { to.into() }))
}

// ---------- Windows' settings and commands ----------

/// Name, other words for it, and the page.
const PAGES: &[(&str, &str, &str)] = &[
    ("Bluetooth & devices", "headphones pair", "bluetooth"),
    ("Wi-Fi", "wifi internet wireless", "network-wifi"),
    ("Network & internet", "ethernet connection", "network-status"),
    ("VPN", "", "network-vpn"),
    ("Mobile hotspot", "tethering", "network-mobilehotspot"),
    ("Display", "resolution monitor screen brightness scale refresh rate", "display"),
    ("Night light", "blue light", "nightlight"),
    ("Sound", "audio speakers microphone volume output", "sound"),
    ("Notifications", "do not disturb focus", "notifications"),
    ("Power & battery", "sleep energy", "powersleep"),
    ("Storage", "disk space cleanup drive", "storagesense"),
    ("Multitasking", "snap alt tab desktops", "multitasking"),
    ("Background", "wallpaper desktop", "personalization-background"),
    ("Theme colors", "dark mode light accent transparency", "personalization-colors"),
    ("Themes", "", "themes"),
    ("Lock screen", "", "lockscreen"),
    ("Fonts", "", "fonts"),
    ("Installed apps", "uninstall remove program", "appsfeatures"),
    ("Default apps", "browser", "defaultapps"),
    ("Startup apps", "autostart boot", "startupapps"),
    ("Your account", "microsoft user", "yourinfo"),
    ("Sign-in options", "password pin fingerprint face hello", "signinoptions"),
    ("Date & time", "clock time zone", "dateandtime"),
    ("Language & region", "locale country", "regionlanguage"),
    ("Typing", "keyboard autocorrect", "typing"),
    ("Mouse", "pointer cursor speed scroll", "mousetouchpad"),
    ("Touchpad", "gestures", "devices-touchpad"),
    ("Printers & scanners", "print", "printers"),
    ("USB", "", "usb"),
    ("Camera", "webcam", "camera"),
    ("Game Mode", "gaming", "gaming-gamemode"),
    ("Xbox Game Bar", "gaming overlay", "gaming-gamebar"),
    ("Graphics settings", "gpu performance", "display-advancedgraphics"),
    ("Accessibility", "ease of access magnifier narrator contrast", "easeofaccess-display"),
    ("Privacy & security", "permissions", "privacy"),
    ("Windows Security", "antivirus defender virus firewall", "windowsdefender"),
    ("Windows Update", "check for updates", "windowsupdate"),
    ("Recovery", "reset advanced startup", "recovery"),
    ("Troubleshoot", "fix problems", "troubleshoot"),
    ("Clipboard settings", "", "clipboard"),
    ("Remote Desktop", "", "remotedesktop"),
    ("About this PC", "specs version system name", "about"),
];

/// Settings pages that match: how well, page and name.
pub fn pages(q: &str) -> Vec<(u8, &'static str, &'static str)> {
    if q.chars().count() < 2 {
        return vec![];
    }
    let mut out: Vec<_> = PAGES
        .iter()
        .filter_map(|(name, more, page)| {
            let r = rank(name, q).filter(|r| *r < 2);
            r.or_else(|| more.split(' ').any(|w| !w.is_empty() && w.starts_with(q)).then_some(2)).map(|r| (r, *page, *name))
        })
        .collect();
    out.sort_by_key(|p| p.0);
    out
}

/// Words to type in full enough that nobody restarts by accident.
pub const COMMANDS: &[(&str, &str, usize)] = &[
    ("lock", "Lock", 3),
    ("sleep", "Sleep", 4),
    ("sign out", "Sign out", 6),
    ("restart", "Restart", 6),
    ("shut down", "Shut down", 6),
    ("shutdown", "Shut down", 6),
    ("empty recycle bin", "Empty the Recycle Bin", 5),
    ("screenshot", "Take a screenshot", 5),
    ("show desktop", "Show the desktop", 6),
];

pub fn commands(q: &str) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
    COMMANDS.iter().filter(move |c| q.len() >= c.2 && c.0.starts_with(q)).map(|c| (c.0, c.1))
}

// ---------- the web and programs ----------

fn encoded(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn web(q: &str) -> String {
    format!("https://www.google.com/search?q={}", encoded(q.trim()))
}

/// The address if this looks like one.
pub fn address(q: &str) -> Option<String> {
    let q = q.trim();
    if q.contains(char::is_whitespace) {
        return None;
    }
    let low = q.to_lowercase();
    if low.starts_with("http://") || low.starts_with("https://") {
        return Some(q.into());
    }
    const ENDS: &[&str] = &["com", "org", "net", "io", "gg", "tv", "mn", "dev", "app", "me", "co", "ai", "edu", "gov", "info", "xyz", "uk", "de", "jp", "kr", "ru", "cn"];
    let host = low.split(['/', '?', ':']).next()?;
    let (name, end) = host.rsplit_once('.')?;
    let fine = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '.' || c == '-') && ENDS.contains(&end);
    fine.then(|| format!("https://{q}"))
}

/// A path that exists, with things like %appdata% filled in.
pub fn path(q: &str) -> Option<String> {
    let q = q.trim().trim_matches('"');
    let mut full = q.to_string();
    if let Some((name, rest)) = q.strip_prefix('%').and_then(|r| r.split_once('%')) {
        full = std::env::var(name).ok()? + rest;
    }
    // Only local drives: a missing network folder would hold everything up.
    let local = full.as_bytes().get(1) == Some(&b':') && full.len() > 2 && full.as_bytes()[2] == b'\\';
    (local && Path::new(&full).exists()).then_some(full)
}

/// A program on the path, such as "cmd" or "ping 1.1.1.1": what to run and with what.
pub fn program(q: &str) -> Option<(String, String)> {
    let (name, args) = q.trim().split_once(' ').unwrap_or((q.trim(), ""));
    if name.len() < 3 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        return None;
    }
    let mut buf = [0u16; 300];
    for end in [".exe", ".msc", ".cpl"] {
        let end = HSTRING::from(end);
        let n = unsafe { SearchPathW(PCWSTR::null(), &HSTRING::from(name), &end, Some(&mut buf), None) } as usize;
        if n > 0 && n < buf.len() {
            let found = String::from_utf16_lossy(&buf[..n]);
            let known = [".exe", ".msc", ".cpl"].iter().any(|e| found.to_lowercase().ends_with(e));
            if known {
                return Some((found, args.trim().into()));
            }
        }
    }
    None
}

// ---------- files ----------

const MOST: usize = 80_000;
const SKIP: &[&str] = &["node_modules", "target", "appdata", "__pycache__", "$recycle.bin", "library", "obj"];

/// A folder and the names in it.
type Names = Vec<(PathBuf, Vec<String>)>;

fn look_through(roots: &[String]) -> Names {
    let mut out: Names = vec![];
    let mut count = 0;
    let mut todo: std::collections::VecDeque<(PathBuf, u8)> = roots.iter().map(|r| (PathBuf::from(r), 0)).collect();
    while let Some((dir, depth)) = todo.pop_front() {
        let Ok(list) = std::fs::read_dir(&dir) else { continue };
        let mut names = vec![];
        for e in list.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(meta) = e.metadata() else { continue };
            use std::os::windows::fs::MetadataExt;
            let attr = meta.file_attributes();
            if name.starts_with(['.', '~']) || attr & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0 {
                continue;
            }
            // Links to folders could go round in circles.
            let link = meta.file_type().is_symlink();
            if meta.is_dir() && !link && depth < 7 && !SKIP.contains(&name.to_lowercase().as_str()) && !roots.iter().any(|r| Path::new(r) == dir.join(&name)) {
                todo.push_back((dir.join(&name), depth + 1));
            }
            names.push(name);
        }
        count += names.len();
        if !names.is_empty() {
            out.push((dir, names));
        }
        if count > MOST {
            break;
        }
    }
    out
}

fn matching(all: &Names, q: &str) -> Vec<String> {
    let mut found: Vec<(u8, usize, &Path, &str)> = vec![];
    for (dir, names) in all {
        for n in names {
            if let Some(r) = rank(n, q) {
                found.push((r, dir.components().count() * 12 + n.len(), dir, n));
            }
        }
    }
    found.sort();
    found.iter().take(8).map(|f| f.2.join(f.3).to_string_lossy().into_owned()).collect()
}

/// Looks for files on its own thread. Send what was typed (or nothing, to get
/// ready); the results arrive as a boxed `(typed, paths)`.
pub fn start(hwnd: HWND, msg: u32) -> Sender<String> {
    let (tx, rx) = channel::<String>();
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        let mut known: Option<(Instant, Names)> = None;
        loop {
            let mut q = match rx.recv_timeout(Duration::from_secs(600)) {
                Ok(q) => q,
                Err(RecvTimeoutError::Timeout) => {
                    known = None; // not searching any more: give the memory back
                    match rx.recv() {
                        Ok(q) => q,
                        Err(_) => return,
                    }
                }
                Err(_) => return,
            };
            if known.as_ref().is_none_or(|k| k.0.elapsed().as_secs() > 300) {
                known = Some((Instant::now(), look_through(&crate::apps::user_folders())));
            }
            q = rx.try_iter().last().unwrap_or(q); // only the latest matters
            if q.is_empty() {
                continue;
            }
            let found = known.as_ref().map(|k| matching(&k.1, &q)).unwrap_or_default();
            let p = Box::into_raw(Box::new((q, found)));
            unsafe {
                if PostMessageW(Some(HWND(target as _)), msg, WPARAM(0), LPARAM(p as isize)).is_err() {
                    drop(Box::from_raw(p));
                }
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums() {
        let is = |q: &str, a: &str| assert_eq!(sum(q).as_deref(), Some(a), "{q}");
        is("12*3+4", "40");
        is("2+3*4", "14");
        is("(2+3)^2", "25");
        is("-2^2+10", "6");
        is("0.1+0.2", "0.3");
        is("1/3", "0.333333333");
        is("20% of 50", "10");
        is("200+10%", "220");
        is("200*10%", "20");
        is("1,000 x 3 =", "3000");
        is("sqrt(16)+1", "5");
        is("2*(3+4", "14");
        for no in ["12", "steam", "", "2+", "1/0", "visual studio 2022", "-5", "a+b", "3 x", "c++", "((((((((((((((((((((((((1+1"] {
            assert_eq!(sum(no), None, "{no}");
        }
    }

    #[test]
    fn units() {
        assert_eq!(convert("5 km in miles").as_deref(), Some("3.1069 miles"));
        assert_eq!(convert("20c to f").as_deref(), Some("68 F"));
        assert_eq!(convert("-40 f in c").as_deref(), Some("-40 C"));
        assert_eq!(convert("10 in in cm").as_deref(), Some("25.4 cm"));
        assert_eq!(convert("5 km in kg"), None);
        assert_eq!(convert("5 apples"), None);
    }

    #[test]
    fn addresses_and_words() {
        assert_eq!(address("youtube.com").as_deref(), Some("https://youtube.com"));
        assert_eq!(address("github.com/a?b=c").as_deref(), Some("https://github.com/a?b=c"));
        for no in ["notes.txt", "hello", "a b.com", ".com", "3.5"] {
            assert_eq!(address(no), None, "{no}");
        }
        assert_eq!(web("a&b \u{444}"), "https://www.google.com/search?q=a%26b%20%D1%84");
        assert_eq!(pages("blue")[0].1, "bluetooth");
        assert!(pages("uninstall").iter().any(|p| p.1 == "appsfeatures"));
        assert_eq!(commands("res").count(), 0);
        assert_eq!(commands("restart").next(), Some(("restart", "Restart")));
    }

    #[test]
    fn finds_files() {
        let dir = std::env::temp_dir().join("lightbar-find-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("school\\node_modules")).unwrap();
        std::fs::write(dir.join("school\\Lab report.docx"), "").unwrap();
        std::fs::write(dir.join("school\\node_modules\\report.js"), "").unwrap();
        let all = look_through(&[dir.to_string_lossy().into_owned()]);
        let found = matching(&all, "report");
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("school\\Lab report.docx"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

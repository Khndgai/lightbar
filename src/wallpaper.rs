//! Picks three colours from the current wallpaper: Wallpaper Engine's if it is
//! running, otherwise the normal Windows one. A quiet thread checks every few
//! seconds whether the wallpaper changed, and only then opens a picture.
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::Ordering,
        mpsc::{channel, Sender},
    },
    time::{Duration, SystemTime},
};

use windows::{
    core::PWSTR,
    Win32::{
        Foundation::*,
        System::{Com::*, Diagnostics::ToolHelp::*, Threading::*},
        UI::WindowsAndMessaging::*,
    },
};

use crate::{
    apps::Icon,
    theme::{self, WALLPAPER},
};

const CHECK_EVERY: Duration = Duration::from_secs(5);

/// Returns a sender: poke it to check right away.
pub fn start(hwnd: HWND, msg: u32) -> Sender<()> {
    let (tx, rx) = channel();
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut engine: Option<PathBuf> = None;
        let mut last = None;
        for round in 0u32.. {
            if theme::PALETTE.load(Ordering::Relaxed) == WALLPAPER {
                // Listing programs is the slow part, so do it less often.
                if round % 6 == 0 || engine.is_none() && round < 6 {
                    engine = running_engine();
                }
                let source = engine.as_ref().and_then(|c| stamp(c)).or_else(|| stamp(&windows_wallpaper()?));
                if source.is_some() && source != last {
                    let path = &source.as_ref().unwrap().0;
                    let picture = if engine.as_ref() == Some(path) { engine_preview(path) } else { Some(path.clone()) };
                    // If Wallpaper Engine's picture can't be used, try Windows' own.
                    let found = picture.and_then(|p| colors_of(&p)).or_else(|| colors_of(&windows_wallpaper()?));
                    if let Some(c) = found {
                        for (slot, v) in theme::FROM_WALLPAPER.iter().zip(c) {
                            slot.store(v, Ordering::Relaxed);
                        }
                        unsafe {
                            let _ = PostMessageW(Some(HWND(target as _)), msg, WPARAM(0), LPARAM(0));
                        }
                        last = source;
                    }
                }
            }
            if let Err(std::sync::mpsc::RecvTimeoutError::Disconnected) = rx.recv_timeout(CHECK_EVERY) {
                return;
            }
        }
    });
    tx
}

/// A file and when it last changed.
fn stamp(p: &Path) -> Option<(PathBuf, SystemTime)> {
    Some((p.to_path_buf(), std::fs::metadata(p).ok()?.modified().ok()?))
}

/// The settings file of the running Wallpaper Engine.
fn running_engine() -> Option<PathBuf> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more && found.is_none() {
            let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase();
            if name == "wallpaper64.exe" || name == "wallpaper32.exe" {
                if let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, e.th32ProcessID) {
                    let mut buf = [0u16; 1024];
                    let mut n = buf.len() as u32;
                    if QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok() {
                        let exe = PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]));
                        found = Some(exe.with_file_name("config.json")).filter(|c| c.is_file());
                    }
                    let _ = CloseHandle(p);
                }
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

fn windows_wallpaper() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    unsafe {
        SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32, Some(buf.as_mut_ptr() as _), Default::default()).ok()?;
    }
    let n = buf.iter().position(|c| *c == 0)?;
    let set = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    let copy = PathBuf::from(std::env::var_os("APPDATA")?).join("Microsoft\\Windows\\Themes\\TranscodedWallpaper");
    [set, copy].into_iter().find(|p| p.is_file())
}

/// The preview picture that comes with the selected wallpaper.
fn engine_preview(config: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(config).ok()?;
    let file = PathBuf::from(selected_file(&text, &std::env::var("USERNAME").unwrap_or_default())?);
    // The wallpaper's folder is the one with project.json in it.
    let dir = file.ancestors().skip(1).take(3).find(|d| d.join("project.json").is_file()).or(file.parent())?;
    let named = std::fs::read_to_string(dir.join("project.json")).ok().and_then(|t| text_after(&t, "\"preview\""));
    named
        .into_iter()
        .chain(["preview.jpg", "preview.gif", "preview.png"].map(String::from))
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}

fn selected_file(config: &str, user: &str) -> Option<String> {
    // Settings are kept per Windows user; "...recent" lists have similar names,
    // but the closing quote tells them apart.
    let mine = config.find(&format!("\"{user}\"")).map_or(config, |i| &config[i..]);
    let now = &mine[mine.find("\"wallpaperconfig\"")?..];
    let picked = &now[now.find("\"selectedwallpapers\"")?..];
    text_after(picked, "\"file\"")
}

/// Reads `key : "text"` out of JSON.
fn text_after(json: &str, key: &str) -> Option<String> {
    let rest = json[json.find(key)? + key.len()..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => out.push(chars.next()?),
            c => out.push(c),
        }
    }
}

fn colors_of(picture: &Path) -> Option<[u32; 3]> {
    // Animated previews often fade in from black, so look at several frames.
    let frames = Icon::from_frames(&std::fs::read(picture).ok()?, 64, 8)?;
    let px: Vec<u32> = frames.into_iter().flat_map(|f| f.px).collect();
    (!px.is_empty()).then(|| pick(&px))
}

/// Hue 0..360, saturation and brightness 0..1.
fn to_hsv(rgb: u32) -> (f32, f32, f32) {
    let [r, g, b] = [16, 8, 0].map(|s| (rgb >> s & 255) as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}

fn from_hsv(h: f32, s: f32, v: f32) -> u32 {
    let f = |n: f32| {
        let k = (n + h / 60.0) % 6.0;
        ((v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)) * 255.0).round() as u32
    };
    f(5.0) << 16 | f(3.0) << 8 | f(1.0)
}

/// The three colours that stand out most, brightened enough to show on glass.
fn pick(px: &[u32]) -> [u32; 3] {
    const BINS: usize = 24; // 15 degrees of hue each
    let mut bins = [(0.0f32, 0.0f32, 0.0f32, 0.0f32); BINS]; // weight, hue offset, sat, val
    let (mut colourful, mut n) = (0.0, 0.0);
    for p in px.iter().filter(|p| **p >> 24 > 128) {
        let (h, s, v) = to_hsv(*p & 0xffffff);
        n += v; // so dark areas don't make a colourful picture count as grey
        let w = s * v; // greys and near-blacks say little about the mood
        colourful += w;
        if w > 0.04 {
            let i = (h / 15.0) as usize % BINS;
            let b = &mut bins[i];
            *b = (b.0 + w, b.1 + w * (h - i as f32 * 15.0), b.2 + w * s, b.3 + w * v);
        }
    }
    // How vivid the picture is overall, so a grey one gives muted colours.
    let vivid = (colourful / f32::max(n, 1.0) * 2.5).clamp(0.0, 1.0);
    let mut found: Vec<(f32, u32)> = Vec::new();
    let mut left = bins;
    let total: f32 = bins.iter().map(|b| b.0).sum();
    while found.len() < 3 {
        let (i, b) = left.iter().copied().enumerate().max_by(|a, b| a.1 .0.total_cmp(&b.1 .0)).unwrap();
        if b.0 <= total * 0.03 {
            break;
        }
        let (s, v) = (b.2 / b.0, b.3 / b.0);
        let hue = i as f32 * 15.0 + b.1 / b.0;
        found.push((hue, from_hsv(hue, (s * 1.1).clamp(0.35, 0.80) * (0.4 + 0.6 * vivid), (v * 1.3).clamp(0.70, 1.0))));
        // The next colour should look different: drop this one's neighbours.
        for d in [BINS - 2, BINS - 1, 0, 1, 2] {
            left[(i + d) % BINS].0 = 0.0;
        }
    }
    match found[..] {
        [] => [0x9AA0AA, 0x7C828C, 0xB4B8C0], // black and white picture
        // One main colour: use lighter and darker relatives of it.
        [(h, a)] => {
            let (_, s, v) = to_hsv(a);
            [a, from_hsv((h + 18.0) % 360.0, s * 0.8, (v * 1.1).min(1.0)), from_hsv((h + 342.0) % 360.0, s, v * 0.8)]
        }
        [(_, a), (_, b)] => [a, b, crate::canvas::lerp(a, b, 0.5)],
        _ => [found[0].1, found[1].1, found[2].1],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_selected_wallpaper() {
        let c = r#"{"?installdirectory":"D:/x","hanga":{"general":{"wallpaperconfigrecent":[{"config":{"selectedwallpapers":{"Monitor0":{"file":"old"}}}}],
            "wallpaperconfig" : {"layout":0,"selectedwallpapers" : {"Monitor0" : {"file" : "D:\/a\/3204303358\/scene.pkg"}}}}}}"#;
        assert_eq!(selected_file(c, "hanga").as_deref(), Some("D:/a/3204303358/scene.pkg"));
        assert_eq!(selected_file(c, "someone else").as_deref(), Some("D:/a/3204303358/scene.pkg"));
        assert_eq!(selected_file("{}", "hanga"), None);
    }

    #[test]
    fn colours_survive_the_round_trip() {
        for c in [0xFF8040u32, 0x2F8CFF, 0x18C7B0, 0x808080, 0x7C5CFF] {
            let (h, s, v) = to_hsv(c);
            assert_eq!(from_hsv(h, s, v), c);
        }
    }

    #[test]
    fn picks_the_main_colours() {
        let mut px = vec![0xff1040c0u32; 600];
        px.extend(vec![0xffd06010u32; 300]);
        px.extend(vec![0xff202020u32; 900]);
        let c = pick(&px);
        assert!((to_hsv(c[0]).0 - 223.0).abs() < 8.0 && (to_hsv(c[1]).0 - 25.0).abs() < 8.0);
        assert_eq!(pick(&vec![0xff777777u32; 100])[0], 0x9AA0AA);
    }
}

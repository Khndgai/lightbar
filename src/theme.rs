//! Colours, and the frosted-glass backdrop. Windows itself draws the blur, so
//! it costs this program nothing while idle.
use std::{
    ffi::c_void,
    mem::size_of,
    sync::atomic::{AtomicU32, AtomicU8, Ordering},
};
use windows::{
    core::{s, w, BOOL, PCSTR, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        System::{LibraryLoader::*, Registry::*},
    },
};

#[derive(Clone, Copy, PartialEq)]
pub struct Theme {
    pub bg: u32,
    pub fg: u32,
    pub dim: u32,
    pub accent: u32,
    /// False means a plain solid background.
    pub glass: bool,
    pub light: bool,
    /// How solid the tint is, 0-255. Drawn by us, so it can fade.
    pub tint: u8,
    /// Three colours washed softly through the glass, and how strongly.
    pub wash: [u32; 3],
    pub strength: f32,
}

use crate::canvas::lerp;

/// Glass styles, picked from the bar's right-click menu.
pub const BLURRED: u8 = 0;
pub const CLEAR: u8 = 1;
pub const SOLID: u8 = 2;
pub static STYLE: AtomicU8 = AtomicU8::new(BLURRED);

/// Colour sets, also picked from the right-click menu.
pub const PALETTES: [(&str, [u32; 3]); 6] = [
    ("Match wallpaper", [0; 3]), // filled in from FROM_WALLPAPER
    ("Aurora", [0x7C5CFF, 0x2F8CFF, 0x18C7B0]),
    ("Sunset", [0xFF5E8A, 0xFF8A4C, 0xA85CFF]),
    ("Ocean", [0x1FA2FF, 0x12C8D8, 0x3B6BFF]),
    ("Candy", [0xFF7AB8, 0xC77DFF, 0x7AA2FF]),
    ("None", [0, 0, 0]),
];
pub const WALLPAPER: u8 = 0;
pub static PALETTE: AtomicU8 = AtomicU8::new(WALLPAPER);
/// Set by wallpaper.rs. Starts as Aurora until the wallpaper has been read.
pub static FROM_WALLPAPER: [AtomicU32; 3] = [AtomicU32::new(0x7C5CFF), AtomicU32::new(0x2F8CFF), AtomicU32::new(0x18C7B0)];

/// Tint strength from 0 (invisible) to 255 (solid): (bar, start menu).
/// Without blur the menu needs more tint, or its text gets hard to read.
const TINT_BLURRED: (u32, u32) = (0x30, 0x50);
const TINT_CLEAR: (u32, u32) = (0x58, 0xB4);

/// Windows only blurs when Settings > Personalization > Colors >
/// "Transparency effects" is on.
pub fn windows_blur_on() -> bool {
    personalize(w!("EnableTransparency"), 1) != 0
}

pub fn is_dark() -> bool {
    personalize(w!("AppsUseLightTheme"), 1) == 0
}

fn personalize(name: PCWSTR, default: u32) -> u32 {
    let (mut v, mut size) = (0u32, 4u32);
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as _),
            Some(&mut size),
        )
    };
    if r == ERROR_SUCCESS { v } else { default }
}

impl Theme {
    pub fn read() -> Self {
        let (mut argb, mut opaque) = (0u32, BOOL::default());
        unsafe {
            if DwmGetColorizationColor(&mut argb, &mut opaque).is_err() || argb & 0xffffff == 0 {
                argb = 0x4CA0E0;
            }
        }
        let accent = argb & 0xffffff;
        let glass = STYLE.load(Ordering::Relaxed) != SOLID;
        let (name, mut wash) = PALETTES[PALETTE.load(Ordering::Relaxed) as usize % PALETTES.len()];
        let strength = if name == "None" { 0.0 } else { 1.0 };
        if name == "Match wallpaper" {
            wash = [0, 1, 2].map(|i| FROM_WALLPAPER[i].load(Ordering::Relaxed));
        }
        if name == "None" {
            wash = [accent; 3];
        }
        if personalize(w!("SystemUsesLightTheme"), 0) != 0 {
            Theme { bg: 0xF3F3F5, fg: 0x1A1A1A, dim: 0x5E5E62, accent, glass, light: true, tint: 0, wash, strength }
        } else {
            // Lift the accent a little so it stays readable on dark glass.
            let lift = |s: u32| ((accent >> s & 255) * 3 + 255) / 4;
            let accent = lift(16) << 16 | lift(8) << 8 | lift(0);
            // The dark tint leans gently towards the main colour.
            let bg = if strength > 0.0 { lerp(0x141416, wash[0], 0.10) } else { 0x17171A };
            Theme { bg, fg: 0xF5F5F7, dim: 0xB4B4BA, accent, glass, light: false, tint: 0, wash, strength }
        }
    }

    /// Turn a window into rounded glass. Clears `glass` if Windows refuses.
    pub fn apply(&mut self, hwnd: HWND, is_menu: bool) {
        #[repr(C)]
        struct Accent { state: u32, flags: u32, abgr: u32, animation: u32 }
        #[repr(C)]
        struct Data { attribute: u32, data: *mut c_void, size: usize }
        type SetAttribute = unsafe extern "system" fn(HWND, *mut Data) -> BOOL;

        let abgr = |rgb: u32| (rgb & 0xff) << 16 | rgb & 0xff00 | rgb >> 16 & 0xff;
        // With Windows' blur switched off, plain see-through glass still works.
        let blur = STYLE.load(Ordering::Relaxed) == BLURRED && windows_blur_on();
        let tints = if blur { TINT_BLURRED } else { TINT_CLEAR };
        let tint = if is_menu { tints.1 } else { tints.0 } + if self.light { 0x20 } else { 0 };
        self.tint = tint.min(255) as u8;
        let mut accent = Accent {
            state: match (self.glass, blur) {
                (false, _) => 0,
                (true, false) => 2, // see-through
                (true, true) => 4,  // acrylic blur
            },
            flags: 2,
            abgr: 1 << 24 | abgr(self.bg), // 0 would switch the effect off
            animation: 0,
        };
        let mut data = Data { attribute: 19, data: &mut accent as *mut _ as _, size: size_of::<Accent>() };
        unsafe {
            // Not in the official headers, but it is what glass taskbar tools use.
            let set = GetModuleHandleW(w!("user32.dll"))
                .ok()
                .and_then(|m| GetProcAddress(m, s!("SetWindowCompositionAttribute")))
                .map(|f| std::mem::transmute::<_, SetAttribute>(f));
            if !set.is_some_and(|f| f(hwnd, &mut data).as_bool()) {
                self.glass = false;
            }
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
            let border: u32 = 0xFFFF_FFFE; // "no outline"
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as _, 4);
        }
    }
}

impl Theme {
    /// Menus open on top of other text. Without blur that would show through.
    pub fn over_text(&mut self) {
        if self.tint as u32 >= TINT_CLEAR.1 {
            self.tint = self.tint.max(0xDC);
        }
    }
}

/// Let system windows follow dark mode (undocumented, harmless if missing).
pub fn dark_menus() {
    unsafe {
        if let Ok(m) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
            if let Some(f) = GetProcAddress(m, PCSTR(135 as _)) {
                let set_preferred_app_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
                set_preferred_app_mode(1); // 1 = allow dark
            }
        }
    }
}

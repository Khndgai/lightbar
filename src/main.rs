#![windows_subsystem = "windows"]
//! LightBar: a small native taskbar that only does work when something changes.
mod anim;
mod apps;
mod audio;
mod canvas;
mod categories;
mod clipboard;
mod dates;
mod dropping;
mod find;
mod home;
mod media;
mod menu;
mod net;
mod network;
mod osd;
mod quick;
mod install;
mod loader;
mod panel;
mod start;
mod stats;
mod taskbar;
mod theme;
mod timers;
mod tray;
mod update;
mod vinyl;
mod wallpaper;
mod weather;
mod winkey;

use std::{cell::{Cell, RefCell}, collections::HashMap,
    mem::size_of,
    sync::{atomic::Ordering, OnceLock},
};

use anim::Spring;
use apps::{Icon, Key, KeyCache, Settings};
use audio::Audio;
use canvas::{inside, lerp, make_font, rect, Canvas};
use network::Network;
use media::{Cmd, Place, Track, Update};
use menu::{END, SUB, TICK};
use stats::Stats;
use panel::{Kind, Playing, Quick, Stage, View};
use theme::Theme;
use timers::Timer;
use weather::Weather;
use windows::{
    core::{w, PWSTR},
    Win32::{
        Foundation::*,
        Globalization::*,
        Graphics::Gdi::*,
        System::{
            DataExchange::AddClipboardFormatListener, LibraryLoader::GetModuleHandleW, Power::*, SystemInformation::GetLocalTime,
            Threading::{AttachThreadInput, CreateMutexW, GetCurrentThread, GetCurrentThreadId, SetThreadPriority, WaitForSingleObject, THREAD_PRIORITY_HIGHEST},
        },
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
};

const WM_APPBAR: u32 = WM_APP + 1;
const WM_VOLUME: u32 = WM_APP + 2;
const WM_AUDIO_DEVICE: u32 = WM_APP + 3;
const WM_WEATHER: u32 = WM_APP + 4;
const WM_MEDIA: u32 = WM_APP + 5;
const WM_WALLPAPER: u32 = WM_APP + 6;
const WM_LOADED: u32 = WM_APP + 7;
const WM_NETWORK: u32 = WM_APP + 8;
const WM_TRAY: u32 = WM_APP + 9;
const WM_QUICK: u32 = WM_APP + 10;
const WM_BRIGHTNESS: u32 = WM_APP + 11;
const WM_WIN_KEY: u32 = WM_APP + 12;
const WM_UPDATE: u32 = WM_APP + 13;
const TIMER_CLOCK: usize = 1;
const TIMER_HOVER: usize = 8;
const TIMER_COUNT: usize = 9;
const TIMER_CLIP: usize = 10;
const TIMER_PASTE: usize = 11;
const TIMER_ALERT: usize = 12;
const TIMER_OFFER: usize = 13;
const TIMER_AWAY: usize = 14;
const TIMER_SPRING: usize = 15;
const TIMER_LEFT: usize = 16;
const TIMER_REFRESH: usize = 2;
const TIMER_STATS: usize = 3;
const TIMER_CHECK: usize = 5;
const TIMER_DOCK: usize = 7;
const HSHELL_LANGUAGE_CHANGED: u32 = 8;
const TIMER_WEATHER: usize = 4;
const STATS_EVERY_MS: u32 = 2000;
/// Album art.
const ART: i32 = 28;
const LEFT_SIDE: [Hit; 3] = [Hit::Weather, Hit::Stats, Hit::Timer];
/// Space around the floating bar.
const MARGIN: i32 = 6;

// Not provided by the `windows` crate (values from winuser.h / winnt.h).
const HSHELL_RUDEAPPACTIVATED: u32 = 0x8004;
const HSHELL_FLASH: u32 = 0x8006;
const HSHELL_REDRAW: u32 = 6;
const GUID_BATTERY_PERCENTAGE_REMAINING: windows::core::GUID =
    windows::core::GUID::from_u128(0xa7ad8041_b45a_4cae_87a3_eecbb468a9e1);

static SHELLHOOK: OnceLock<u32> = OnceLock::new();
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

thread_local! {
    /// Where the bar belongs on the screen, also while it is out of sight.
    static PLACE: Cell<RECT> = const { Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) };
    static BAR: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    /// Is a strip of the screen kept free for the bar?
    static RESERVED: Cell<bool> = const { Cell::new(false) };
}

thread_local!(static APP: RefCell<Option<App>> = const { RefCell::new(None) });

/// Run `f` on the app state. Never call anything that shows a menu or moves the
/// window inside `f`: Windows would call back into `wndproc` while it is borrowed.
fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    None,
    Start,
    App(usize),
    Volume,
    Battery,
    Clock,
    Weather,
    Stats,
    Song,
    Previous,
    Play,
    Next,
    Network,
    Language,
    Tray,
    Icon(usize),
    Timer,
    Desktop,
}

struct Group {
    key: Key,
    name: String,
    windows: Vec<HWND>,
    pinned: bool,
    attention: bool,
    /// Unread messages, if the app says so.
    badge: u32,
}

/// Where each thing on the bar is in its movement; 0.0 to 1.0 except `x`.
#[derive(Default)]
struct Motion {
    hover: Spring,
    press: Spring,
    active: Spring,
    shown: Spring,
    x: Spring,
}

/// An app button being dragged along the bar.
struct Drag {
    key: Key,
    start: i32,
    /// How far into the button it was grabbed, and where the mouse is now.
    grab: f32,
    x: f32,
    moving: bool,
}

struct App {
    hwnd: HWND,
    tip: HWND,
    dpi: i32,
    canvas: Option<Canvas>,
    text: HFONT,
    glyph: HFONT,
    small: HFONT,
    tiny: HFONT,
    theme: Theme,
    settings: Settings,
    groups: Vec<Group>,
    names: HashMap<Key, String>,
    icons: HashMap<Key, Option<Icon>>,
    keys: KeyCache,
    active: HWND,
    flashing: Vec<HWND>,
    layout: Vec<(Hit, RECT)>,
    hover: Hit,
    pressed: Hit,
    audio: Option<Audio>,
    stats: Stats,
    weather: Option<Weather>,
    track: Option<Track>,
    place: Option<Place>,
    quick: quick::State,
    player: std::sync::mpsc::Sender<Cmd>,
    spotify: Option<(Key, Icon)>,
    wallpaper: std::sync::mpsc::Sender<()>,
    fullscreen: bool,
    frames: anim::Frames,
    motion: HashMap<String, Motion>,
    /// The highlight that glides to the app in front: left, width, strength.
    glide: [Spring; 3],
    wash: Option<[[Spring; 3]; 3]>,
    song_shown: Spring,
    /// Asking Windows for these takes a while, so remember them between changes.
    volume: Option<(u32, bool)>,
    battery: Option<(u8, bool)>,
    network: Network,
    language: Option<String>,
    tray: Vec<tray::TrayIcon>,
    tray_open: bool,
    /// Room the tray icons take up right now, while sliding in or out.
    tray_w: Spring,
    /// Asked apps for their icons at this time; ignore the echo of that.
    asked: Option<std::time::Instant>,
    loader: std::sync::mpsc::Sender<loader::Job>,
    waiting: Vec<Key>,
    drag: Option<Drag>,
    timers: Vec<Timer>,
    /// Don't show previews again for this app until the mouse has left it.
    no_preview: Option<Key>,
    paste_to: HWND,
    pinned: Vec<apps::Pin>,
    /// The icon size last asked for, per app.
    asked_px: HashMap<Key, i32>,
    /// Out of sight, or on its way there, until the mouse comes back.
    away: bool,
    out: Spring,
    /// An invisible line along the edge that passes the mouse on to the bar.
    edge: HWND,
    /// The main colour of each icon, for the glow behind it.
    colors: HashMap<Key, u32>,
    /// Recent files: path, and the program that opens it (path and Store name).
    opened: Vec<(Key, String, String)>,
    /// Something is being dragged over the bar; true if it is files.
    guest: Option<bool>,
}

impl Group {
    /// Unread messages, from the titles. Not for browsers: that would be
    /// whichever page happens to be open.
    fn count(&mut self) -> bool {
        let n = if apps::private_window(&self.key).is_some() { 0 } else { self.windows.iter().map(|h| apps::unread(&apps::title(*h))).max().unwrap_or(0) };
        std::mem::replace(&mut self.badge, n) != n
    }
}

impl App {
    fn px(&self, v: i32) -> i32 {
        (v * self.dpi + 48) / 96
    }

    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn make_fonts(&mut self) {
        self.canvas = None; // it remembers text drawn with the old fonts
        unsafe {
            let _ = DeleteObject(self.text.into());
            let _ = DeleteObject(self.glyph.into());
            let _ = DeleteObject(self.small.into());
            let _ = DeleteObject(self.tiny.into());
            self.tiny = make_font(w!("Segoe UI Variable Text"), self.px(10), 600);
            self.small = make_font(w!("Segoe UI Variable Text"), self.px(11), 400);
            self.text = make_font(w!("Segoe UI Variable Text"), self.px(13), 400);
            self.glyph = make_font(w!("Segoe Fluent Icons"), self.px(16), 400);
        }
    }

    /// Spotify from its own installer or from the Store, if it is on this PC.
    fn find_spotify(&mut self) {
        let exe = format!("{}\\Spotify\\Spotify.exe", std::env::var("APPDATA").unwrap_or_default());
        let store = "app:SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify".to_string();
        let size = self.px(22);
        self.spotify = if std::path::Path::new(&exe).exists() {
            apps::load_icon(&exe, None, size).map(|i| (exe, i))
        } else {
            apps::load_icon(&store, None, size).map(|i| (store, i))
        };
    }

    /// Rebuild the button list: pins first, then other running apps.
    fn refresh(&mut self) {
        let windows = apps::list_windows();
        self.keys.keep_only(&windows);
        self.flashing.retain(|h| windows.contains(h));

        // Keep everything in the order it was already shown, so apps stay
        // where they were dragged; new pins and apps go to the end.
        let mut groups: Vec<Group> = Vec::new();
        for g in std::mem::take(&mut self.groups) {
            let pinned = self.settings.pins.iter().any(|p| apps::same(p, &g.key));
            if pinned || !g.windows.is_empty() {
                groups.push(Group { windows: vec![], pinned, attention: false, badge: 0, ..g });
            }
        }
        for key in &self.settings.pins {
            if !groups.iter().any(|g| apps::same(&g.key, key)) {
                groups.push(Group { key: key.clone(), name: String::new(), windows: vec![], pinned: true, attention: false, badge: 0 });
            }
        }
        // EnumWindows lists front-to-back; reversed gives a steadier order.
        for h in windows.into_iter().rev() {
            let Some(key) = self.keys.get(h) else { continue };
            let key = self.pinned.iter().find(|p| p.covers(&key)).map_or(key, |p| p.key.clone());
            let i = groups.iter().position(|g| apps::same(&g.key, &key)).unwrap_or_else(|| {
                groups.push(Group { key, name: String::new(), windows: vec![], pinned: false, attention: false, badge: 0 });
                groups.len() - 1
            });
            groups[i].windows.push(h);
            groups[i].attention |= self.flashing.contains(&h);
        }
        groups.retain(|g| g.pinned || !g.windows.is_empty());

        let size = self.px(self.settings.icon);
        for g in &mut groups {
            g.windows.sort_by_key(|h| h.0 as isize); // stable menu order
            g.count();
            g.name = self.names.entry(g.key.clone()).or_insert_with(|| apps::short_name(&g.key)).clone();
            if self.asked_px.get(&g.key) != Some(&size) && !self.waiting.contains(&g.key) {
                self.asked_px.insert(g.key.clone(), size);
                self.waiting.push(g.key.clone());
                let window = g.windows.first().map(|h| h.0 as isize);
                let _ = self.loader.send(loader::Job::App { key: g.key.clone(), window, size });
            }
        }
        self.icons.retain(|k, _| groups.iter().any(|g| g.key == *k));
        self.names.retain(|k, _| groups.iter().any(|g| g.key == *k));
        self.asked_px.retain(|k, _| groups.iter().any(|g| g.key == *k));
        self.groups = groups;
        self.redraw();
    }

    /// The middle of something on the bar, in screen coordinates.
    fn middle(&self, hit: Hit) -> i32 {
        let mut p = POINT::default();
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut p);
        }
        self.layout.iter().find(|l| l.0 == hit).map_or(p.x, |(_, r)| p.x + (r.left + r.right) / 2)
    }

    /// The dragged app takes the place it is hovering over.
    fn drag_to(&mut self, x: i32) {
        let Some(d) = &mut self.drag else { return };
        d.x = x as f32;
        let from = self.groups.iter().position(|g| g.key == d.key);
        let places = self.layout.iter().filter_map(|(h, r)| if let Hit::App(i) = h { Some((*i, r)) } else { None });
        let nearest = places.min_by_key(|(_, r)| {
            let middle = d.x - d.grab + (r.right - r.left) as f32 / 2.0;
            ((r.left + r.right) as f32 / 2.0 - middle).abs() as i32
        });
        if let (Some(from), Some((to, _))) = (from, nearest) {
            if from != to {
                let g = self.groups.remove(from);
                self.groups.insert(to, g);
            }
        }
        self.redraw();
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        // The gaps between buttons and the space around the bar count too, so
        // the mouse can simply be thrown at the edge of the screen.
        let (r, m) = (bar_place(), self.px(MARGIN) + 1);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if x < -m || y < -m || x > w + m || y > h + m {
            return Hit::None;
        }
        let (edge, half) = (self.px(5), self.px(2));
        let (x, y) = (x.clamp(edge, (w - edge).max(edge)), h / 2);
        let near = |r: &RECT, by: i32| inside(&RECT { left: r.left - by, right: r.right + by, ..*r }, x, y);
        let find = |by: i32| self.layout.iter().find(|(_, r)| near(r, by)).map(|l| l.0);
        find(0).or_else(|| find(half)).unwrap_or(Hit::None)
    }

    /// For the now playing panel.
    fn now_playing(&self) -> Option<Playing> {
        let t = self.track.as_ref()?;
        let place = self.place.map(|mut p| {
            if p.playing != t.playing {
                p.jump(p.now());
                p.playing = t.playing;
            }
            p
        });
        Some(Playing { title: t.title.clone(), artist: t.artist.clone(), cover: t.cover.clone(), playing: t.playing, place })
    }

    fn tooltip(&self, hit: Hit) -> String {
        match hit {
            Hit::Start => "Start".into(),
            Hit::App(i) => match self.groups.get(i) {
                Some(g) if self.settings.previews && !g.windows.is_empty() => String::new(), // previews say it all
                Some(g) if g.windows.len() == 1 => apps::title(g.windows[0]),
                Some(g) if g.windows.len() > 1 => format!("{} ({} windows)", g.name, g.windows.len()),
                Some(g) => g.name.clone(),
                None => String::new(),
            },
            Hit::Volume => match self.volume {
                Some((_, true)) => "Muted. Middle-click to unmute".into(),
                Some((p, _)) => format!("Volume {p}%. Scroll to change, click for each app"),
                None => String::new(),
            },
            Hit::Battery => self.battery.map_or(String::new(), |(p, c)| {
                format!("{p}%{}", if c { ", plugged in" } else { " remaining" })
            }),
            Hit::Network => format!("{}. Click for quick settings", self.network.name()),
            Hit::Language => "Keyboard language. Click to switch".into(),
            Hit::Tray => if self.tray_open { "Hide tray icons" } else { "Show tray icons" }.into(),
            Hit::Icon(i) => self.tray.get(i).map_or(String::new(), |t| t.tip.clone()),
            Hit::Clock => date(DATE_LONGDATE),
            Hit::Song => match &self.track {
                Some(t) if t.artist.is_empty() => t.title.clone(),
                Some(t) => format!("{} - {}", t.title, t.artist),
                None => "Open Spotify".into(),
            },
            Hit::Previous => "Previous".into(),
            Hit::Play => if self.track.as_ref().is_some_and(|t| t.playing) { "Pause" } else { "Play" }.into(),
            Hit::Next => "Next".into(),
            Hit::Weather => match &self.weather {
                Some(w) => w.describe(),
                None => format!("Getting the weather for {}...", self.settings.city),
            },
            Hit::Stats => {
                let s = &self.stats;
                format!("CPU {}%, memory {:.1} of {:.1} GB. Click for Task Manager", s.cpu, s.used_gb, s.total_gb)
            }
            Hit::Timer => match &self.timers[..] {
                [t] if t.label.is_empty() => "Timer. Click to pause or cancel".into(),
                list => list.iter().map(|t| format!("{} {}", t.text(), t.label)).collect::<Vec<_>>().join(", "),
            },
            Hit::Desktop => "Show desktop".into(),
            Hit::None => String::new(),
        }
    }

    /// The theme with its colours part-way to the new ones after a change.
    fn moving_theme(&mut self) -> Theme {
        let mut t = self.theme;
        let split = |c: u32| [16, 8, 0].map(|s| (c >> s & 255) as f32);
        let now = self.wash.get_or_insert(t.wash.map(|c| split(c).map(Spring::new)));
        for (now, to) in now.iter_mut().zip(&mut t.wash) {
            for (v, to) in now.iter_mut().zip(split(*to)) {
                self.frames.ease(v, to, anim::SLOW, 1.5);
            }
            *to = now.iter().fold(0, |c, v| c << 8 | (v.at.max(0.0) as u32).min(255));
        }
        t
    }

    /// Move everything one frame along.
    fn advance(&mut self, menu_open: bool, fresh: bool, slide: f32) {
        let first = fresh || self.motion.is_empty();
        let f = &mut self.frames;
        let mut old = std::mem::take(&mut self.motion);
        let mut front = None;
        for &(hit, r) in &self.layout {
            let (id, active) = match hit {
                Hit::App(i) => (self.groups[i].key.clone(), self.groups[i].windows.contains(&self.active)),
                Hit::Icon(i) => (format!("{:?}", self.tray[i].key), false),
                _ => (format!("{hit:?}"), hit == Hit::Start && menu_open),
            };
            // These sit next to the tray icons and move along with them.
            let slides = matches!(hit, Hit::Tray | Hit::Song | Hit::Previous | Hit::Play | Hit::Next) || (self.settings.left && LEFT_SIDE.contains(&hit));
            let x = r.left as f32 + if slides { slide } else { 0.0 };
            let mut m = old.remove(&id).unwrap_or(Motion { x: Spring::new(x), shown: Spring::new(first as u8 as f32), ..Default::default() });
            f.fade(&mut m.hover, self.hover == hit, anim::QUICK);
            f.fade(&mut m.press, self.pressed == hit, anim::QUICK);
            f.fade(&mut m.active, active, anim::NORMAL);
            f.fade(&mut m.shown, true, anim::NORMAL);
            if first || !matches!(hit, Hit::App(_) | Hit::Icon(_) | Hit::Start) {
                m.x = Spring::new(x);
            }
            f.ease(&mut m.x, x, anim::NORMAL, 0.05);
            if let Some(d) = self.drag.as_ref().filter(|d| d.moving && d.key == id) {
                m.x = Spring::new(d.x - d.grab); // stays under the mouse
            }
            if active && hit != Hit::Start {
                front = Some((if self.drag.as_ref().is_some_and(|d| d.moving && d.key == id) { m.x.at } else { x }, (r.right - r.left) as f32));
            }
            self.motion.insert(id, m);
        }
        if let Some((x, w)) = front {
            if self.glide[2].at < 0.05 || first {
                (self.glide[0], self.glide[1]) = (Spring::new(x), Spring::new(w)); // appear in place
            }
            f.ease(&mut self.glide[0], x, anim::NORMAL, 0.05);
            f.ease(&mut self.glide[1], w, anim::NORMAL, 0.05);
        }
        f.fade(&mut self.glide[2], front.is_some(), anim::NORMAL);
        f.fade(&mut self.song_shown, true, anim::NORMAL * 1.5);
        f.fade(&mut self.out, !self.away, anim::NORMAL);
    }

    /// Returns true if something is still moving.
    fn paint(&mut self, target: HDC) -> bool {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let (w, h) = (rc.right, rc.bottom);
        let fresh = self.canvas.as_ref().is_none_or(|c| (c.w, c.h) != (w, h));
        if fresh {
            self.canvas = Canvas::new(w, h, None);
        }
        let Some(mut c) = self.canvas.take() else { return false };
        self.frames.begin();
        let t = self.moving_theme();
        let (pad, gap) = (self.px(8), self.px(4));
        let btn = h - gap * 2;
        let art = self.px(ART).min(btn - self.px(4));
        let two_lines = btn >= self.px(34);
        let radius = self.px(10) as f32;
        c.glass(&t, None);
        self.layout.clear();
        let mut pills: Vec<RECT> = Vec::new();

        // Left side: weather, then CPU and memory.
        let mut edge = gap;
        let sun = self.px(20);
        let degrees = self.weather.as_ref().map_or("--".into(), |w| format!("{}\u{b0}", w.temp));
        let sky = self.weather.as_ref().map_or("", |w| w.sky_name());
        if self.settings.weather {
            let words = c.text_width(self.text, &degrees).max(if two_lines { c.text_width(self.small, sky) } else { 0 });
            let bw = pad * 2 + sun + self.px(7) + words;
            self.layout.push((Hit::Weather, rect(edge, gap, bw, btn)));
            pills.push(rect(edge, gap, bw, btn));
            edge += bw + gap;
        }
        // Fixed widths, so the numbers don't make things jump around.
        let font = if two_lines { self.small } else { self.text };
        let (label_w, value_w) = (c.text_width(font, "RAM ") + self.px(4), c.text_width(font, "100%") + self.px(if two_lines { 4 } else { 8 }));
        let meter = self.px(38);
        if self.settings.stats {
            // Two short rows, or side by side on a thin bar.
            let bw = pad * 2 + if two_lines { label_w + meter + value_w } else { (label_w + value_w) * 2 };
            self.layout.push((Hit::Stats, rect(edge, gap, bw, btn)));
            pills.push(rect(edge, gap, bw, btn));
            edge += bw + gap;
        }

        let count = self.timers.iter().min_by_key(|t| (t.is_paused(), t.text().len(), t.text()));
        let count = count.map(|t| (t.text(), t.is_paused()));
        if let Some((words, _)) = &count {
            let bw = pad * 2 + sun + self.px(4) + c.text_width(self.text, &words.replace(|c: char| c.is_ascii_digit(), "0"));
            self.layout.push((Hit::Timer, rect(edge, gap, bw, btn)));
            pills.push(rect(edge, gap, bw, btn));
            edge += bw + gap;
        }

        // Right side, laid out from the edge inwards: clock, status, music.
        let (day, time) = (day(), time());
        let clock = format!("{day}   {time}");
        let clock_w = if two_lines { c.text_width(self.text, &time).max(c.text_width(self.small, &day)) + pad * 2 } else { c.text_width(self.text, &clock) + pad * 2 };
        let corner = self.px(12);
        self.layout.push((Hit::Desktop, rect(w - gap - corner, gap, corner, btn)));
        let mut right = w - gap - corner - clock_w;
        self.layout.push((Hit::Clock, rect(right, gap, clock_w, btn)));
        let mut status = Vec::new();
        if let Some((p, charging)) = self.battery {
            let level = (p as u32 + 5) / 10;
            status.push((Hit::Battery, if charging { 0xEBAB } else { 0xEBA0 } + level.min(10)));
        }
        if let Some((p, muted)) = self.volume {
            status.push((Hit::Volume, if muted { 0xE74F } else { 0xE992 + p.div_ceil(34).min(3) }));
        }
        // These are only needed while the Windows taskbar isn't there to show them.
        let alone = taskbar::is_hidden();
        if alone {
            status.push((Hit::Network, self.network.glyph()));
        }
        for (hit, _) in &status {
            right -= self.px(34);
            self.layout.push((*hit, rect(right, gap, self.px(34), btn)));
        }
        if alone {
            if let Some(l) = &self.language {
                let bw = c.text_width(self.text, l) + pad * 2;
                right -= bw;
                self.layout.push((Hit::Language, rect(right, gap, bw, btn)));
            }
        }
        // The tray icons are tucked away behind an arrow until it is clicked.
        let icons: Vec<usize> = (0..self.tray.len()).filter(|i| alone && self.tray[*i].is_shown()).collect();
        let (arrow, count_icons) = (self.px(28), icons.len() as i32);
        let words = self.track.as_ref().map(|t| c.text_width(self.text, &t.title).max(c.text_width(self.small, &t.artist)));
        // Leave more room for apps on small screens.
        let most = self.px(if w < self.px(1200) { 90 } else { 160 });
        let song = words.map_or(btn, |words| (btn - art) / 2 + art + pad + words.min(most) + pad + self.px(30) * 3);
        let mut music = self.settings.music;
        let (tray_end, mut tray_slot, mut tray_w) = (right, arrow, 0);
        if count_icons > 0 {
            if self.tray_open {
                let room = right - arrow - gap * 3 - edge - (btn + gap) * (self.groups.len() as i32 + 1);
                music &= count_icons * arrow <= room - song; // the icons go first
                tray_slot = arrow.min(room / count_icons).max(self.px(18));
                tray_w = tray_slot * count_icons;
            }
            right -= tray_w + arrow;
            self.layout.push((Hit::Tray, rect(right, gap, arrow, btn)));
        }
        if fresh || count_icons == 0 {
            self.tray_w = Spring::new(tray_w as f32);
        }
        self.frames.ease(&mut self.tray_w, tray_w as f32, anim::NORMAL, 0.05);
        // The layout is already final; `slide` is how far the picture is behind.
        let slide = tray_w as f32 - self.tray_w.at;
        let tray_edge = tray_end as f32 - self.tray_w.at;
        let status_pill = [right as f32 + slide, gap as f32, (w - gap) as f32, (gap + btn) as f32];
        let mut song_pill = None;
        if music {
            right -= gap;
            let end = right;
            if self.track.is_some() {
                for hit in [Hit::Next, Hit::Play, Hit::Previous] {
                    right -= self.px(30);
                    self.layout.push((hit, rect(right, gap, self.px(30), btn)));
                }
                let bw = song - self.px(30) * 3;
                right -= bw;
                self.layout.push((Hit::Song, rect(right, gap, bw, btn)));
            } else {
                right -= btn;
                self.layout.push((Hit::Song, rect(right, gap, btn, btn)));
            }
            song_pill = Some(rect(right, gap, end - right, btn));
        }

        // Start and apps sit in the middle, and shrink if there are too many.
        let n = self.groups.len() as i32;
        let slot = (btn + gap).min((right - edge - gap) / (n + 1)).max(1);
        let total = slot * (n + 1) - gap;
        let on_left = self.settings.left;
        let left = if on_left { gap } else { ((w - total) / 2).min(right - gap - total).max(edge) };
        if on_left {
            // The rest moves over to the other side.
            let by = right - edge;
            let moved = |r: RECT| RECT { left: r.left + by, right: r.right + by, ..r };
            self.layout.iter_mut().filter(|l| LEFT_SIDE.contains(&l.0)).for_each(|l| l.1 = moved(l.1));
            pills.iter_mut().for_each(|p| *p = moved(*p));
        }
        self.layout.push((Hit::Start, rect(left, gap, (slot - gap).max(1), btn)));
        for i in 0..self.groups.len() {
            self.layout.push((Hit::App(i), rect(left + slot * (i as i32 + 1), gap, (slot - gap).max(1), btn)));
        }

        if self.tray_open || self.tray_w.at > 0.5 {
            for (k, i) in icons.iter().rev().enumerate() {
                self.layout.push((Hit::Icon(*i), rect(tray_end - tray_slot * (k as i32 + 1), gap, tray_slot, btn)));
            }
        }

        let (pill, strength) = if t.light { (0xFFFFFF, 0.35) } else { (0x000000, 0.22) };
        c.shift.0 = if on_left { slide } else { 0.0 };
        for p in pills {
            c.round(p, radius, pill, strength);
        }
        c.shift.0 = 0.0;
        c.fade_at(status_pill, radius, (pill, pill), strength);
        let menu_open = start::is_open();
        self.advance(menu_open, fresh, slide);
        if let Some(p) = song_pill {
            c.shift = (slide, 0.0);
            c.opacity = self.motion.get(&format!("{:?}", Hit::Song)).map_or(1.0, |m| m.shown.at);
            c.round(p, radius, pill, strength);
            (c.shift, c.opacity) = ((0.0, 0.0), 1.0);
        }
        let [x, gw, strength] = self.glide.map(|s| s.at);
        c.fade_at([x, gap as f32, x + gw, (gap + btn) as f32], radius, (t.wash[0], t.wash[1]), 0.55 * strength);
        // Whatever is being dragged goes on top of the rest.
        let held = self.drag.as_ref().filter(|d| d.moving).map(|d| d.key.clone());
        let is_held = |hit: Hit| matches!(hit, Hit::App(i) if Some(&self.groups[i].key) == held.as_ref());
        let order = self.layout.iter().filter(|l| !is_held(l.0)).chain(self.layout.iter().filter(|l| is_held(l.0)));
        for &(hit, r) in order {
            let id = match hit {
                Hit::App(i) => self.groups[i].key.clone(),
                Hit::Icon(i) => format!("{:?}", self.tray[i].key),
                _ => format!("{hit:?}"),
            };
            let Some(m) = self.motion.get(&id) else { continue };
            let (hover, press, active, shown) = (m.hover.at, m.press.at, m.active.at, m.shown.at);
            c.shift = (m.x.at - r.left as f32, 0.0);
            c.opacity = shown;
            if let Hit::Icon(_) = hit {
                // Uncovered as the arrow slides past.
                c.opacity *= ((r.right as f32 - tray_edge) / (r.right - r.left) as f32).clamp(0.0, 1.0);
            }
            if hit == Hit::Start {
                c.fade(r, radius, (t.wash[0], t.wash[1]), 0.55 * active);
            }
            if hit != Hit::Desktop {
                c.round(r, radius, t.fg, 0.10 * hover + 0.08 * press);
            }
            // Icons grow in when they appear and dip slightly when pressed.
            let size = if is_held(hit) { 1.12 } else { (0.5 + 0.5 * shown) * (1.0 - 0.14 * press) * (1.0 + 0.10 * hover) };
            let (rw, rh) = (r.right - r.left, r.bottom - r.top);
            let mut button = |code: u32, size: HFONT| {
                c.text(size, &char::from_u32(code).unwrap_or(' ').to_string(), r, t.fg, DT_CENTER);
            };
            match hit {
                Hit::Start => {
                    // The dots keep up with the size of the icons.
                    let scaled = |v: i32| ((self.px(v * self.settings.icon) + 12) / 24).max(1);
                    let (dot, step) = (scaled(4), scaled(7));
                    let (x0, y0) = (r.left + (rw - step * 2 - dot) / 2, r.top + (rh - step * 2 - dot) / 2);
                    for i in 0..9 {
                        // Brighter versions of the theme's colours, corner to corner.
                        let mix = lerp(t.wash[0], t.wash[2], (i % 3 + i / 3) as f32 / 4.0);
                        let color = lerp(mix, t.fg, 0.45 + 0.55 * active);
                        c.round(rect(x0 + i % 3 * step, y0 + i / 3 * step, dot, dot), dot as f32 / 2.0, color, 1.0);
                    }
                }
                Hit::App(i) => {
                    let g = &self.groups[i];
                    if g.attention {
                        c.round(r, radius, 0xE8912D, 0.45);
                    }
                    if let Some(rgb) = self.colors.get(&g.key).filter(|_| hover > 0.0) {
                        // A pool of the icon's own colour.
                        let middle = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
                        c.glow(middle, rw as f32 * 0.62, *rgb, 0.45 * hover);
                    }
                    if let Some(Some(icon)) = self.icons.get(&g.key) {
                        // Until it is loaded again after a change of size.
                        let fit = self.px(self.settings.icon) as f32 / icon.w.max(icon.h).max(1) as f32;
                        let fit = if (fit - 1.0).abs() < 0.03 { 1.0 } else { fit };
                        c.icon_at(icon, rect(r.left, r.top - self.px(1), rw, rh), size * fit);
                    } else if self.icons.contains_key(&g.key) {
                        // It has no picture, or was removed from this PC.
                        let s = self.px(self.settings.icon);
                        let spot = rect(r.left + (rw - s) / 2, r.top + (rh - s) / 2 - self.px(1), s, s);
                        c.fade(spot, s as f32 / 4.0, (t.wash[0], t.wash[2]), 0.8);
                        let initial: String = g.name.chars().take(1).flat_map(char::to_uppercase).collect();
                        c.text(self.text, &initial, spot, 0xFFFFFF, DT_CENTER);
                    }
                    // Small dot = open, wide = in front, two = several windows.
                    if !g.windows.is_empty() {
                        let (lh, two) = (self.px(3), g.windows.len() > 1);
                        let lw = self.px(4) as f32 + self.px(10) as f32 * active;
                        let x = r.left as f32 + (rw as f32 - lw - if two { self.px(6) as f32 } else { 0.0 }) / 2.0;
                        let y = r.bottom - lh - self.px(1);
                        let a = 0.6 + 0.4 * active;
                        let (y0, y1) = (y as f32, (y + lh) as f32);
                        c.fade_at([x, y0, x + lw, y1], lh as f32 / 2.0, (t.fg, t.fg), a);
                        if two {
                            let x = x + lw + self.px(2) as f32;
                            c.fade_at([x, y0, x + self.px(4) as f32, y1], lh as f32 / 2.0, (t.fg, t.fg), a);
                        }
                    }
                    if g.badge > 0 {
                        let words = if g.badge > 99 { "99+".into() } else { g.badge.to_string() };
                        let bh = self.px(15);
                        let bw = (c.text_width(self.tiny, &words) + self.px(8)).max(bh);
                        let half = self.px(self.settings.icon) / 2;
                        // Over the icon's corner, but inside the button.
                        let x = (r.left + rw / 2 + half - bw + self.px(6)).min(r.right - bw);
                        let spot = rect(x, (r.top + rh / 2 - half - self.px(5)).max(r.top), bw, bh);
                        c.round(spot, bh as f32 / 2.0, 0xE5484D, 1.0);
                        c.text(self.tiny, &words, spot, 0xFFFFFF, DT_CENTER);
                    }
                }
                Hit::Clock if two_lines => {
                    let top = r.top + (rh - self.px(36)) / 2;
                    c.text(self.text, &time, rect(r.left, top + self.px(1), rw - pad, self.px(18)), t.fg, DT_RIGHT);
                    c.text(self.small, &day, rect(r.left, top + self.px(17), rw - pad, self.px(16)), t.dim, DT_RIGHT);
                }
                Hit::Clock => c.text(self.text, &clock, r, t.fg, DT_CENTER),
                Hit::Desktop => {
                    let (lw, lh) = (self.px(3) as f32, rh as f32 * (0.34 + 0.16 * hover));
                    let (x, y) = ((r.left + r.right) as f32 / 2.0 - lw / 2.0, (r.top + r.bottom) as f32 / 2.0 - lh / 2.0);
                    c.fade_at([x, y, x + lw, y + lh], lw / 2.0, (t.fg, t.fg), 0.22 + 0.6 * hover);
                }
                Hit::Timer => {
                    if let Some((words, paused)) = &count {
                        let icon = if *paused { "\u{E769}" } else { "\u{E916}" };
                        c.text(self.glyph, icon, rect(r.left + pad, r.top, sun, rh), t.fg, DT_CENTER);
                        let x = r.left + pad + sun + self.px(4);
                        c.text(self.text, words, rect(x, r.top, r.right - x, rh), t.fg, DT_LEFT);
                    }
                }
                Hit::Tray => button(if self.tray_open { 0xE76C } else { 0xE76B }, self.glyph),
                Hit::Icon(i) => {
                    if let Some(icon) = self.tray.get(i).and_then(|t| t.icon.as_ref()) {
                        c.icon_at(icon, r, size);
                    }
                }
                Hit::Language => {
                    if let Some(l) = &self.language {
                        c.text(self.text, l, r, t.fg, DT_CENTER);
                    }
                }
                Hit::Battery if self.battery.is_some_and(|(p, charging)| p <= 15 && !charging) => {
                    let code = status.iter().find(|s| s.0 == hit).map_or(0x20, |s| s.1);
                    c.text(self.glyph, &char::from_u32(code).unwrap_or(' ').to_string(), r, 0xFF6A5C, DT_CENTER);
                }
                Hit::Volume | Hit::Battery | Hit::Network => {
                    button(status.iter().find(|s| s.0 == hit).map_or(0x20, |s| s.1), self.glyph);
                }
                Hit::Previous => button(0xE892, self.glyph),
                Hit::Play => button(if self.track.as_ref().is_some_and(|t| t.playing) { 0xE769 } else { 0xE768 }, self.glyph),
                Hit::Next => button(0xE893, self.glyph),
                Hit::Song => {
                    c.opacity = shown * self.song_shown.at;
                    let spot = rect(r.left + (rh - art) / 2, r.top + (rh - art) / 2, art, art);
                    let cover = self.track.as_ref().and_then(|t| t.art.as_ref());
                    if let Some(i) = cover.or(self.spotify.as_ref().map(|s| &s.1)) {
                        c.icon_at(i, spot, size * art as f32 / self.px(ART) as f32);
                    } else {
                        c.fade(spot, self.px(7) as f32, (0x1ED76A, 0x149C4C), 1.0);
                        c.text(self.glyph, "\u{EC4F}", spot, 0xFFFFFF, DT_CENTER);
                    }
                    if let Some(track) = &self.track {
                        let x = spot.right + pad;
                        let room = r.right - gap - x;
                        if track.artist.is_empty() || !two_lines {
                            c.text(self.text, &track.title, rect(x, r.top, room, rh), t.fg, DT_LEFT);
                        } else {
                            c.text(self.text, &track.title, rect(x, r.top + (rh - self.px(36)) / 2 + self.px(1), room, self.px(18)), t.fg, DT_LEFT);
                            c.text(self.small, &track.artist, rect(x, r.top + (rh - self.px(36)) / 2 + self.px(17), room, self.px(16)), t.dim, DT_LEFT);
                        }
                        // How far along the song is.
                        if let Some(p) = self.place.filter(|p| p.length > 0.0 && two_lines) {
                            let y = (r.bottom - self.px(3)) as f32;
                            let (x, end, thin) = (x as f32, (r.right - self.px(4)) as f32, self.px(2) as f32);
                            let at = x + (end - x) * (p.now() / p.length) as f32;
                            c.fade_at([x, y, end, y + thin], thin / 2.0, (t.fg, t.fg), 0.12);
                            c.fade_at([x, y, at.max(x + thin), y + thin], thin / 2.0, (lerp(t.wash[0], 0xFFFFFF, 0.25), lerp(t.wash[2], 0xFFFFFF, 0.25)), 1.0);
                        }
                    }
                }
                Hit::Weather => {
                    if let Some(w) = &self.weather {
                        weather::draw(&mut c, w.code, w.day, r.left + pad, r.top + (rh - sun) / 2, sun, t.light);
                    }
                    let x = r.left + pad + sun + self.px(7);
                    if two_lines && !sky.is_empty() {
                        let top = r.top + (rh - self.px(36)) / 2;
                        c.text(self.text, &degrees, rect(x, top + self.px(1), r.right - x, self.px(18)), t.fg, DT_LEFT);
                        c.text(self.small, sky, rect(x, top + self.px(17), r.right - x, self.px(16)), t.dim, DT_LEFT);
                    } else {
                        c.text(self.text, &degrees, rect(x, r.top, r.right - x, rh), t.fg, DT_LEFT);
                    }
                }
                Hit::Stats => {
                    let mut x = r.left + pad;
                    for (i, (label, value, tint)) in [("CPU", self.stats.cpu, t.wash[0]), ("RAM", self.stats.ram, t.wash[2])].into_iter().enumerate() {
                        if two_lines {
                            let row = self.px(16);
                            let y = r.top + rh / 2 + if i == 0 { -row } else { 0 };
                            c.text(self.small, label, rect(x, y, label_w, row), t.dim, DT_LEFT);
                            c.text(self.small, &format!("{value}%"), rect(x + label_w + meter, y, value_w, row), t.fg, DT_RIGHT);
                            let mh = self.px(4);
                            let bar = rect(x + label_w, y + (row - mh) / 2, meter, mh);
                            let tint = if value >= 90 { 0xFF5A4F } else { lerp(tint, 0xFFFFFF, 0.2) };
                            c.round(bar, mh as f32 / 2.0, t.fg, 0.14);
                            c.round(rect(bar.left, bar.top, (meter * value as i32 / 100).max(mh), mh), mh as f32 / 2.0, tint, 1.0);
                            continue;
                        }
                        let line = rh - self.px(5);
                        c.text(self.text, label, rect(x, r.top, label_w, line), t.dim, DT_LEFT);
                        c.text(self.text, &format!("{value}%"), rect(x + label_w, r.top, value_w, line), t.fg, DT_LEFT);
                        // A little meter underneath, red when nearly full.
                        let (mw, mh) = (label_w + value_w - self.px(12), self.px(3));
                        let y = r.bottom - self.px(9);
                        let tint = if value >= 90 { 0xFF5A4F } else { lerp(tint, 0xFFFFFF, 0.2) };
                        c.round(rect(x, y, mw, mh), mh as f32 / 2.0, t.fg, 0.14);
                        c.round(rect(x, y, (mw * value as i32 / 100).max(mh), mh), mh as f32 / 2.0, tint, 1.0);
                        x += label_w + value_w;
                    }
                }
                Hit::None => {}
            }
        }
        c.opacity = 1.0;
        c.shift = (0.0, 0.0);
        if alone {
            let o = bar_place();
            if let Ok(mut places) = tray::PLACES.lock() {
                places.clear();
                for (hit, r) in &self.layout {
                    if let Hit::Icon(i) = hit {
                        places.push((self.tray[*i].key, rect(r.left + o.left, r.top + o.top, r.right - r.left, r.bottom - r.top)));
                    }
                }
            }
        }
        c.show(target);
        self.canvas = Some(c);
        self.frames.end()
    }
}

// ---------- small system helpers ----------

fn date(kind: ENUM_DATE_FORMATS_FLAGS) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetDateFormatEx(None, kind, None, None, Some(&mut buf), None) };
    String::from_utf16_lossy(&buf[..(n - 1).max(0) as usize])
}

/// Short date such as "Sat 26 Dec".
fn day() -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetDateFormatEx(None, Default::default(), None, w!("ddd d MMM"), Some(&mut buf), None) };
    String::from_utf16_lossy(&buf[..(n - 1).max(0) as usize])
}

fn time() -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(None, TIME_NOSECONDS, None, None, Some(&mut buf)) };
    String::from_utf16_lossy(&buf[..(n - 1).max(0) as usize])
}

/// (percent, plugged in), or None on a PC without a battery.
/// Such as "Sunday, 27 December".
pub fn long_date() -> String {
    let mut buf = [0u16; 96];
    let n = unsafe { GetDateFormatEx(None, Default::default(), None, w!("dddd, d MMMM"), Some(&mut buf), None) };
    String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
}

fn battery() -> Option<(u8, bool)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    (s.BatteryFlag & 128 == 0 && s.BatteryLifePercent <= 100).then_some((s.BatteryLifePercent, s.ACLineStatus == 1))
}

pub fn press_win_plus(key: VIRTUAL_KEY) {
    let ev = |vk, up| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() }, ..Default::default() },
        },
    };
    let seq = [ev(VK_LWIN, false), ev(key, false), ev(key, true), ev(VK_LWIN, true)];
    unsafe {
        SendInput(&seq, size_of::<INPUT>() as i32);
    }
}

pub fn activate(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
}

/// Bring one of our windows to the front, ready for typing. Windows only
/// allows that right after input, so give it some: a mouse move of nothing.
pub fn take_focus(h: HWND) {
    unsafe {
        let nothing = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
        SendInput(&[nothing], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(h);
        let front = GetForegroundWindow();
        if front != h {
            // Second try: borrow the front window's right to do so.
            let (me, them) = (GetCurrentThreadId(), GetWindowThreadProcessId(front, None));
            let joined = AttachThreadInput(me, them, true).as_bool();
            let _ = SetForegroundWindow(h);
            if joined {
                let _ = AttachThreadInput(me, them, false);
            }
        }
        let _ = SetFocus(Some(h));
    }
}

/// The running app under the mouse, if any.
pub fn hovered_app() -> Option<Key> {
    with(|a| match a.hover {
        Hit::App(i) => a.groups.get(i).filter(|g| !g.windows.is_empty()).map(|g| g.key.clone()),
        _ => None,
    })
    .flatten()
}

pub fn ask_city() {
    if let Some((dpi, top)) = with(|a| (a.dpi, a.settings.top)) {
        start::ask_city(dpi, top);
    }
}

/// Open a panel from its place on the bar, or close it if it is open.
fn toggle_panel(hit: Hit, kind: Kind) {
    if panel::showing() == Some(kind) {
        return panel::close();
    }
    let view = match kind {
        Kind::Mixer => match audio::Mixer::load() {
            Ok(m) => View::Mixer(m),
            Err(_) => return,
        },
        Kind::Player => match with(|a| a.now_playing()).flatten() {
            Some(p) => View::Player(p),
            None => return open_player(),
        },
        Kind::Quick => match with(|a| Quick { state: a.quick.clone(), volume: a.volume, battery: a.battery, cable: a.network == Network::Cable }) {
            Some(q) => View::Quick(q),
            None => return,
        },
        Kind::Calendar => View::Calendar(dates::today().0, dates::today().1),
        _ => View::Forecast(with(|a| a.weather.clone()).flatten().map(Box::new)),
    };
    if let Some((x, dpi, top)) = with(|a| (a.middle(hit), a.dpi, a.settings.top)) {
        osd::hide();
        panel::show(view, x, dpi, top);
    }
    // These show what is known already, then catch up.
    match kind {
        Kind::Player => player(Cmd::Watch(true)),
        Kind::Quick => quick::send(quick::Cmd::Load),
        _ => {}
    }
}

/// Show an app's windows. Returns false if there is nothing to show.
fn show_previews(i: usize) -> bool {
    let what = with(|a| {
        let g = a.groups.get(i).filter(|g| !g.windows.is_empty() && a.settings.previews && a.drag.is_none())?;
        Some((g.key.clone(), g.windows.clone(), a.middle(Hit::App(i)), a.dpi, a.settings.top))
    });
    let Some(Some((key, windows, x, dpi, top))) = what else { return false };
    if panel::previewing().as_ref() != Some(&key) {
        panel::previews(&key, &windows, x, dpi, top);
    }
    true
}

pub fn add_timer(seconds: u64, label: &str) {
    with(|a| {
        a.timers.push(Timer::new(seconds, label));
        timers::save(&a.timers);
        a.redraw();
        unsafe {
            SetTimer(Some(a.hwnd), TIMER_COUNT, 250, None);
        }
    });
}

/// Called a few times a second while timers run.
fn count_down(hwnd: HWND) {
    thread_local!(static SHOWN: RefCell<String> = const { RefCell::new(String::new()) });
    let done = with(|a| {
        let (done, left): (Vec<_>, Vec<_>) = std::mem::take(&mut a.timers).into_iter().partition(|t| t.is_done());
        a.timers = left;
        let now: String = a.timers.iter().map(|t| t.text()).collect();
        if SHOWN.replace(now.clone()) != now || !done.is_empty() {
            a.redraw();
        }
        if !done.is_empty() {
            timers::save(&a.timers);
        }
        if a.timers.is_empty() {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_COUNT);
            }
        }
        (done, a.middle(Hit::Timer), a.dpi, a.settings.top)
    });
    if let Some((done, x, dpi, top)) = done.filter(|d| !d.0.is_empty()) {
        let names: Vec<&str> = done.iter().map(|t| t.label.as_str()).filter(|l| !l.is_empty()).collect();
        panel::show(View::Alert(names.join(", ")), x, dpi, top);
        ring();
        unsafe {
            SetTimer(Some(hwnd), TIMER_ALERT, 2500, None);
        }
    }
}

thread_local!(static OFFERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

/// Tell about a newer version. It never gets in the way of something else.
fn offer_update(hwnd: HWND) {
    let Some(version) = update::waiting() else { return };
    let busy = with(|a| a.fullscreen) != Some(false) || panel::showing().is_some() || start::is_open();
    unsafe {
        // Later if busy; otherwise this is when it goes away again.
        SetTimer(Some(hwnd), TIMER_OFFER, if busy { 60_000 } else { 30_000 }, None);
    }
    OFFERED.set(!busy);
    if !busy {
        show_update(version, Stage::Offer);
    }
}

fn show_update(version: String, stage: Stage) {
    if let Some((x, dpi, top)) = with(|a| (a.middle(Hit::Clock), a.dpi, a.settings.top)) {
        panel::show(View::Update(version, stage), x, dpi, top);
    }
}

pub fn update_now() {
    if let (Some(version), Some(hwnd)) = (update::waiting(), with(|a| a.hwnd)) {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_OFFER);
        }
        show_update(version, Stage::Working);
        update::install_now(hwnd, WM_UPDATE);
    }
}

fn ring() {
    use windows::Win32::Media::Audio::*;
    unsafe {
        let _ = PlaySoundW(w!("Notification.Looping.Alarm"), None, SND_ALIAS | SND_ASYNC | SND_NOSTOP);
    }
}

fn timer_menu(hwnd: HWND) {
    let Some(list) = with(|a| a.timers.clone()) else { return };
    let mut items = Vec::new();
    for (i, t) in list.iter().enumerate() {
        if i > 0 {
            items.push((0, String::new()));
        }
        let name = if t.label.is_empty() { t.text() } else { format!("{} ({})", t.label, t.text()) };
        items.push((i * 10 + 1, format!("{} {name}", if t.is_paused() { "Resume" } else { "Pause" })));
        items.push((i * 10 + 2, "Add 1 minute".into()));
        items.push((i * 10 + 3, "Cancel".into()));
    }
    let id = menu::run(hwnd, &items);
    if id == 0 {
        return;
    }
    with(|a| {
        // The list may have changed while the menu was open.
        let Some(i) = list.get(id / 10).and_then(|t| a.timers.iter().position(|n| n == t)) else { return };
        match id % 10 {
            1 => a.timers[i].pause_or_resume(),
            2 => a.timers[i].add(60),
            _ => drop(a.timers.remove(i)),
        }
        timers::save(&a.timers);
        a.redraw();
    });
}

/// After picking from the clipboard history: go back to where the user was
/// typing, and paste there.
pub fn paste_into(window: HWND) {
    if window.is_invalid() {
        return;
    }
    with(|a| {
        a.paste_to = window;
        unsafe {
            let _ = SetForegroundWindow(window);
            SetTimer(Some(a.hwnd), TIMER_PASTE, 160, None);
        }
    });
}

fn paste(hwnd: HWND) {
    let to = with(|a| std::mem::take(&mut a.paste_to));
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_PASTE);
        if to.is_some_and(|t| !t.is_invalid() && t == GetForegroundWindow()) {
            let key = |vk, flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } } };
            let up = KEYEVENTF_KEYUP;
            let seq = [key(VK_CONTROL, Default::default()), key(VK_V, Default::default()), key(VK_V, up), key(VK_CONTROL, up)];
            SendInput(&seq, size_of::<INPUT>() as i32);
        }
    }
}

/// Take over from the Windows taskbar, tray icons included.
fn start_replacing(hwnd: HWND) {
    taskbar::hide();
    if taskbar::is_hidden() {
        with(|a| a.asked = Some(std::time::Instant::now()));
        tray::start(hwnd, WM_TRAY);
    }
}

fn stop_replacing() {
    tray::stop();
    with(|a| {
        a.tray.clear();
        a.redraw();
    });
    taskbar::restore();
}

/// Some apps end without taking their icon with them.
fn drop_dead_icons() {
    with(|a| {
        let before = a.tray.len();
        a.tray.retain(|t| t.is_alive());
        if a.tray.len() != before {
            a.redraw();
        }
    });
}

fn start_clock(hwnd: HWND) {
    unsafe {
        let t = GetLocalTime();
        let ms = 60_000 - (t.wSecond as u32 * 1000 + t.wMilliseconds as u32).min(59_999);
        SetTimer(Some(hwnd), TIMER_CLOCK, ms + 20, None);
    }
}

/// Read CPU and memory now, then keep reading only if they are shown.
fn start_stats(hwnd: HWND) {
    let on = with(|a| {
        a.stats.update();
        a.settings.stats
    });
    unsafe {
        if on == Some(true) {
            SetTimer(Some(hwnd), TIMER_STATS, STATS_EVERY_MS, None);
        } else {
            let _ = KillTimer(Some(hwnd), TIMER_STATS);
        }
    }
}

fn update_weather(hwnd: HWND) {
    if let Some(Some(city)) = with(|a| a.settings.weather.then(|| a.settings.city.clone())) {
        weather::fetch(hwnd, WM_WEATHER, city);
    }
}

pub fn set_city(city: String) {
    let hwnd = with(|a| {
        a.settings.city = city;
        a.settings.weather = true;
        a.settings.save();
        a.weather = None;
        a.redraw();
        a.hwnd
    });
    if let Some(hwnd) = hwnd {
        update_weather(hwnd);
    }
}

/// Switching apps rarely changes the list, so check it once things are still.
fn refresh_later(hwnd: HWND) {
    unsafe {
        SetTimer(Some(hwnd), TIMER_CHECK, 400, None);
    }
}

/// Several window events often arrive together; handle them in one go.
fn refresh_soon(hwnd: HWND) {
    unsafe {
        SetTimer(Some(hwnd), TIMER_REFRESH, 60, None);
    }
}

// ---------- docking ----------

fn appbar(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: hwnd, uCallbackMessage: WM_APPBAR, ..Default::default() }
}

pub fn bar_place() -> RECT {
    PLACE.get()
}

pub fn is_bar(hwnd: HWND) -> bool {
    BAR.get() == hwnd
}

/// Take a place along the edge, and unless the bar hides itself, reserve it so
/// maximised windows don't cover the bar.
fn dock(hwnd: HWND) {
    let Some((h, top, m, hides)) = with(|a| (a.px(a.settings.height + MARGIN * 2), a.settings.top, a.px(MARGIN), a.settings.auto_hide)) else { return };
    unsafe {
        let mut d = appbar(hwnd);
        if hides && RESERVED.replace(false) {
            // The only way to give a reserved strip back.
            SHAppBarMessage(ABM_REMOVE, &mut d);
            SHAppBarMessage(ABM_NEW, &mut d);
        }
        d.uEdge = if top { ABE_TOP } else { ABE_BOTTOM };
        d.rc = rect(0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let fit = |rc: &mut RECT| if top { rc.bottom = rc.top + h } else { rc.top = rc.bottom - h };
        fit(&mut d.rc);
        SHAppBarMessage(ABM_QUERYPOS, &mut d);
        fit(&mut d.rc);
        if !hides {
            SHAppBarMessage(ABM_SETPOS, &mut d);
            RESERVED.set(true);
        }
        let r = d.rc;
        put(hwnd, rect(r.left + m, r.top + m, r.right - r.left - m * 2, r.bottom - r.top - m * 2));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    watch_edge();
}

/// Give the bar its place, or as far from it as it has slid.
fn put(hwnd: HWND, r: RECT) {
    PLACE.set(r);
    let by = with(|a| a.slid()).unwrap_or(0);
    unsafe {
        let _ = SetWindowPos(hwnd, None, r.left, r.top + by, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_NOZORDER);
    }
    tray::place(r);
}

// ---------- hiding while the mouse is elsewhere ----------

impl App {
    /// How far the bar is from its place right now.
    fn slid(&self) -> i32 {
        let (r, m) = (bar_place(), self.px(MARGIN));
        let by = ((1.0 - self.out.at) * (r.bottom - r.top + m) as f32).round() as i32;
        if self.settings.top { -by } else { by }
    }
}

/// After a frame: move the bar along. False once it is out of sight.
fn slide(hwnd: HWND) -> bool {
    let Some((by, gone)) = with(|a| {
        let (r, by) = (bar_place(), a.slid());
        let gone = a.away && by.abs() >= r.bottom - r.top + a.px(MARGIN);
        if gone {
            a.out = Spring::new(0.0);
            a.frames.moving = false;
        }
        (by, gone)
    }) else {
        return true;
    };
    unsafe {
        let (r, mut now) = (bar_place(), RECT::default());
        let _ = GetWindowRect(hwnd, &mut now);
        if now.top != r.top + by {
            let _ = SetWindowPos(hwnd, None, r.left, r.top + by, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
        }
        if gone {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    if gone {
        watch_edge();
    }
    !gone
}

/// Bring the bar back if it is hidden.
pub fn reveal() {
    let hwnd = BAR.get();
    let Some(Some(edge)) = with(|a| std::mem::take(&mut a.away).then_some(a.edge)) else { return };
    unsafe {
        let _ = ShowWindow(edge, SW_HIDE);
        if !IsWindowVisible(hwnd).as_bool() {
            with(|a| a.out = Spring::new(0.06)); // a sliver, or it would never be drawn
            let (r, by) = (bar_place(), with(|a| a.slid()).unwrap_or(0));
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.left, r.top + by, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
        SetTimer(Some(hwnd), TIMER_AWAY, 150, None);
    }
}

/// Runs while a bar that hides is visible: leave when it isn't needed.
fn leave_soon(hwnd: HWND) {
    thread_local!(static IDLE: Cell<u32> = const { Cell::new(0) });
    let Some((hides, m, dragging)) = with(|a| (a.settings.auto_hide, a.px(MARGIN), a.drag.is_some() || a.guest.is_some())) else { return };
    if !hides {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_AWAY);
        }
        return;
    }
    let (r, mut p) = (bar_place(), POINT::default());
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    let near = inside(&RECT { left: r.left - m, top: r.top - m, right: r.right + m, bottom: r.bottom + m }, p.x, p.y);
    if near || dragging || start::is_open() || panel::showing().is_some() || menu::is_open() {
        IDLE.set(0);
    } else if IDLE.replace(IDLE.get() + 1) >= 2 {
        IDLE.set(0);
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_AWAY);
        }
        with(|a| {
            a.away = true;
            a.redraw();
        });
    }
}

/// Does a game or video fill the whole screen? Maximised windows don't count.
fn covers_screen(h: HWND) -> bool {
    if h.is_invalid() || is_bar(h) || matches!(apps::class(h).as_str(), "Progman" | "WorkerW" | "#32769") {
        return false;
    }
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
        !IsZoomed(h).as_bool() && r.left <= 0 && r.top <= 0 && r.right >= GetSystemMetrics(SM_CXSCREEN) && r.bottom >= GetSystemMetrics(SM_CYSCREEN)
    }
}

/// The invisible line along the edge is never in front of a game.
fn watch_edge() {
    // With the bar in sight it fills the gap up to the edge, so that clicks
    // there reach the bar. It is only a sliver while the bar is hidden.
    let Some((edge, wanted, top, m, thin)) = with(|a| {
        let gone = a.away && a.out.at == 0.0;
        (a.edge, gone || (!a.away && !a.fullscreen), a.settings.top, a.px(MARGIN), if gone { a.px(2) } else { a.px(MARGIN) })
    }) else {
        return;
    };
    unsafe {
        if wanted && !covers_screen(GetForegroundWindow()) {
            let r = bar_place();
            let y = if top { r.top - m } else { r.bottom + m - thin };
            let _ = SetWindowPos(edge, Some(HWND_TOPMOST), r.left - m, y, r.right - r.left + m * 2, thin, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        } else {
            let _ = ShowWindow(edge, SW_HIDE);
        }
    }
}

fn on_bar_or_edge() -> bool {
    let Some((top, m, away)) = with(|a| (a.settings.top, a.px(MARGIN), a.away)) else { return false };
    let (mut r, mut p) = (bar_place(), POINT::default());
    if top { r.top -= m } else { r.bottom += m }
    unsafe { GetCursorPos(&mut p).is_ok() && !away && inside(&r, p.x, p.y) }
}

/// A place on the edge line, as seen from the bar.
fn on_bar(edge: HWND, lp: LPARAM) -> (i32, i32) {
    let (r, mut p) = (bar_place(), POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 });
    unsafe {
        let _ = ClientToScreen(edge, &mut p);
    }
    (p.x - r.left, p.y - r.top)
}

fn make_edge(inst: HINSTANCE) -> windows::core::Result<HWND> {
    unsafe extern "system" fn edge(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_MOUSEMOVE | WM_LBUTTONDOWN if with(|a| a.away) == Some(true) => {
                if covers_screen(GetForegroundWindow()) {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                } else {
                    reveal();
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
                let (x, y) = on_bar(hwnd, lp);
                set_hover(BAR.get(), with(|a| a.hit(x, y)).unwrap_or(Hit::None));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                SendMessageW(BAR.get(), WM_MOUSELEAVE, None, None);
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONUP => {
                let (x, y) = on_bar(hwnd, lp);
                let at = (y as u16 as u32) << 16 | x as u16 as u32;
                SendMessageW(BAR.get(), msg, Some(wp), Some(LPARAM(at as i32 as isize)))
            }
            WM_MOUSEWHEEL => SendMessageW(BAR.get(), msg, Some(wp), Some(lp)),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    unsafe {
        let class = w!("LightBarEdge");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(edge), hInstance: inst, hCursor: LoadCursorW(None, IDC_ARROW)?, lpszClassName: class, ..Default::default() });
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED;
        let hwnd = CreateWindowExW(ex, class, None, WS_POPUP, 0, 0, 10, 2, None, None, Some(inst), None)?;
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)?; // can't be seen, still feels the mouse
        Ok(hwnd)
    }
}

// ---------- settings the menu can change ----------

pub fn settings() -> Option<Settings> {
    with(|a| a.settings.clone())
}

/// The pinned apps in the order they have on the bar, with their names.
pub fn pins() -> Vec<(Key, String)> {
    with(|a| a.groups.iter().filter(|g| g.pinned).map(|g| (g.key.clone(), g.name.clone())).collect()).unwrap_or_default()
}

/// Add an app to the bar, or take it off.
pub fn set_pinned(pin: &apps::Pin, on: bool) {
    with(|a| {
        a.settings.pins.retain(|p| on || !pin.covers(p));
        if on && !a.settings.pins.iter().any(|p| pin.covers(p)) {
            a.settings.pins.push(pin.key.clone());
        }
        a.pinned = a.settings.pins.iter().map(|p| apps::as_pin(p)).collect();
        a.settings.save();
        a.refresh();
    });
}

/// New sizes for the icons and the bar. While the slider is still held
/// (`done` is false) other windows aren't moved around for it.
pub fn set_sizes(icon: Option<i32>, height: Option<i32>, done: bool) {
    let hwnd = BAR.get();
    let Some((h, top)) = with(|a| {
        let s = &mut a.settings;
        if let Some(v) = icon {
            s.icon = v;
            s.height = s.height.max(v + apps::ROOM);
        }
        if let Some(v) = height {
            s.height = v;
            s.icon = s.icon.min(v - apps::ROOM);
        }
        let now = (s.height, s.top);
        a.redraw();
        (a.px(now.0), now.1)
    }) else {
        return;
    };
    let mut r = bar_place();
    if r.bottom - r.top != h {
        if top { r.bottom = r.top + h } else { r.top = r.bottom - h }
        put(hwnd, r);
    }
    if done {
        with(|a| {
            a.settings.save();
            a.refresh();
        });
        dock(hwnd);
    }
}

pub fn set_tile(v: i32) {
    with(|a| {
        a.settings.tile = v;
        a.settings.save();
    });
}

fn register(hwnd: HWND) {
    unsafe {
        SHAppBarMessage(ABM_NEW, &mut appbar(hwnd));
        RESERVED.set(false);
        // The Windows taskbar takes a moment to give up its space.
        SetTimer(Some(hwnd), TIMER_DOCK, 1500, None);
    }
    dock(hwnd);
}

// ---------- menus and clicks ----------

fn tick(on: bool, label: &str) -> String {
    if on { format!("{TICK}{label}") } else { label.into() }
}

const FIRST_WINDOW: usize = 100;
const RECENT_FILE: usize = 10_000;

fn window_items(windows: &[HWND]) -> Vec<(usize, String)> {
    windows
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let t = apps::title(*h);
            let short: String = t.chars().take(60).collect();
            (FIRST_WINDOW + i, if t.is_empty() { "(untitled)".into() } else { short })
        })
        .collect()
}

pub fn set_volume(level: f32) {
    with(|a| a.audio.as_ref().map(|s| s.set(level)));
}

pub fn toggle_mute() {
    with(|a| a.audio.as_ref().map(|s| s.toggle_mute()));
}

/// A volume key was pressed; Windows didn't hear it.
fn volume_key(key: u16) {
    let now = with(|a| {
        let s = a.audio.as_ref()?;
        let muted = s.get()?.1;
        if key == VK_VOLUME_MUTE.0 || (key == VK_VOLUME_UP.0 && muted) {
            s.toggle_mute();
        }
        if key != VK_VOLUME_MUTE.0 {
            s.step(if key == VK_VOLUME_UP.0 { 2 } else { -2 });
        }
        a.volume = s.get();
        a.redraw();
        a.volume
    });
    if let Some(Some((v, muted))) = now {
        show_level(osd::What::Volume, v, muted);
    }
}

/// Show a changed level, unless an open panel already does.
fn show_level(what: osd::What, percent: u32, muted: bool) {
    let shown = match what {
        osd::What::Volume => panel::update_volume(Some((percent, muted))),
        osd::What::Brightness => panel::showing() == Some(Kind::Quick),
    };
    if let Some((dpi, top)) = with(|a| (a.dpi, a.settings.top)).filter(|_| !shown) {
        osd::show(what, percent as f32 / 100.0, muted, dpi, top);
    }
}

/// The keys are only ours if there is a volume to change.
fn share_keys(a: &App) {
    winkey::VOLUME.store(a.settings.levels && a.volume.is_some(), Ordering::Relaxed);
}

/// Open the start menu if it isn't open yet.
pub fn open_menu() {
    if start::is_open() {
        return;
    }
    if let Some((dpi, top)) = with(|a| (a.dpi, a.settings.top)) {
        start::toggle(dpi, top);
    }
}

/// While a game fills the screen the bar stays behind it, except when the menu
/// is open.
pub fn show_over_game(on: bool) {
    if let Some(Some(hwnd)) = with(|a| a.fullscreen.then_some(a.hwnd)) {
        unsafe {
            let _ = SetWindowPos(hwnd, Some(if on { HWND_TOPMOST } else { HWND_BOTTOM }), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// What is playing now.
pub fn song() -> Option<Playing> {
    with(|a| a.now_playing()).flatten()
}

pub fn player(c: Cmd) {
    with(|a| {
        let _ = a.player.send(c);
    });
}

/// Bring up the app that is playing, or start Spotify.
pub fn open_player() {
    enum Go {
        Window(HWND),
        Start(Key),
        Nothing,
    }
    let go = with(|a| {
        let find = |test: &dyn Fn(&Group) -> bool| a.groups.iter().filter(|g| test(g)).find_map(|g| g.windows.first().copied());
        let window = match &a.track {
            Some(t) if !t.is_spotify() => {
                // Another player, such as a browser: match it by its name.
                let source = t.source.to_lowercase();
                let window = find(&|g| {
                    let exe = g.key.rsplit(['\\', '!']).next().unwrap_or("").to_lowercase();
                    let exe = exe.trim_end_matches(".exe");
                    apps::same(&g.key, &format!("app:{}", t.source)) || (!exe.is_empty() && source.contains(exe))
                });
                return window.map_or(Go::Nothing, Go::Window);
            }
            _ => find(&|g| g.key.to_lowercase().contains("spotify")),
        };
        match (window, &a.spotify) {
            (Some(w), _) => Go::Window(w),
            (None, Some((key, _))) => Go::Start(key.clone()),
            (None, None) => Go::Start("spotify:".into()),
        }
    });
    match go {
        Some(Go::Window(h)) => activate(h),
        Some(Go::Start(key)) => apps::launch(&key),
        _ => {}
    }
}

/// If `hit` is a tray icon, pass the mouse event to its app.
fn tell_tray(hit: Hit, event: u32) -> bool {
    if let Hit::Icon(i) = hit {
        with(|a| {
            if let Some(t) = a.tray.get(i) {
                t.mouse(event);
            }
        });
    }
    matches!(hit, Hit::Icon(_))
}

fn left_click(hwnd: HWND, hit: Hit) {
    match hit {
        Hit::Start => drop(with(|a| (a.dpi, a.settings.top)).map(|(dpi, top)| start::toggle(dpi, top))),
        Hit::Clock => toggle_panel(hit, Kind::Calendar),
        Hit::Timer => timer_menu(hwnd),
        Hit::Battery | Hit::Network => toggle_panel(hit, Kind::Quick),
        Hit::Language => press_win_plus(VK_SPACE),
        Hit::Tray => {
            with(|a| {
                a.tray_open = !a.tray_open;
                a.redraw();
            });
            set_hover(hwnd, Hit::None); // the arrow slides away from the mouse
        }
        Hit::Weather => toggle_panel(hit, Kind::Forecast),
        Hit::Song => toggle_panel(hit, Kind::Player),
        Hit::Previous => player(Cmd::Previous),
        Hit::Play => player(Cmd::Toggle),
        Hit::Next => player(Cmd::Next),
        Hit::Stats => apps::launch("taskmgr.exe"),
        Hit::Volume => toggle_panel(hit, Kind::Mixer),
        Hit::App(i) => {
            let Some(Some((key, windows))) = with(|a| a.groups.get(i).map(|g| (g.key.clone(), g.windows.clone()))) else {
                return;
            };
            // Shift: another window. Ctrl+Shift: as administrator.
            let held = |k: VIRTUAL_KEY| unsafe { GetAsyncKeyState(k.0 as i32) } < 0;
            if held(VK_SHIFT) {
                panel::close();
                return if held(VK_CONTROL) { apps::launch_as_admin(&key) } else { apps::launch(&key) };
            }
            match windows[..] {
                [] => apps::launch(&key),
                [h] => unsafe {
                    with(|a| a.no_preview = Some(key.clone()));
                    panel::close();
                    if GetForegroundWindow() == h && !IsIconic(h).as_bool() {
                        let _ = ShowWindowAsync(h, SW_MINIMIZE);
                    } else {
                        activate(h);
                    }
                },
                _ if show_previews(i) => {}
                _ => {
                    let id = menu::run(hwnd, &window_items(&windows));
                    if let Some(h) = id.checked_sub(FIRST_WINDOW).and_then(|n| windows.get(n)) {
                        activate(*h);
                    }
                }
            }
        }
        Hit::Desktop => press_win_plus(VK_D),
        Hit::Icon(_) | Hit::None => {}
    }
}

/// Windows key + a number: open that app, switch to it, or go through its windows.
fn go_to(i: usize, another: bool) {
    let Some(Some((key, windows, active))) = with(|a| a.groups.get(i).map(|g| (g.key.clone(), g.windows.clone(), a.active))) else { return };
    panel::close();
    if start::is_open() {
        start::close();
    }
    if windows.is_empty() || another {
        return apps::launch(&key);
    }
    match windows.iter().position(|w| *w == active) {
        Some(_) if windows.len() == 1 => unsafe {
            let _ = ShowWindowAsync(windows[0], SW_MINIMIZE);
        },
        Some(n) => bring(windows[(n + 1) % windows.len()]),
        None => bring(last_used(&windows)),
    }
}

/// The one of these that was in front last.
fn last_used(windows: &[HWND]) -> HWND {
    apps::list_windows().into_iter().find(|h| windows.contains(h)).unwrap_or(windows[0])
}

/// Switch to a window without a click to allow it.
fn bring(h: HWND) {
    let nothing = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
    unsafe {
        SendInput(&[nothing], size_of::<INPUT>() as i32);
    }
    activate(h);
}

/// Windows' own tool for picking part of the screen.
pub fn screenshot() {
    apps::launch("ms-screenclip:");
}

/// Scrolling: through an app's windows, or else the volume.
fn wheel(up: bool) {
    let Some(hover) = with(|a| a.hover) else { return };
    match hover {
        Hit::App(i) => {
            let Some(Some((windows, active))) = with(|a| a.groups.get(i).map(|g| (g.windows.clone(), a.active))) else { return };
            if windows.len() > 1 {
                let n = windows.len();
                let next = windows.iter().position(|w| *w == active).map(|k| (k + if up { n - 1 } else { 1 }) % n);
                let h = next.map_or_else(|| last_used(&windows), |k| windows[k]);
                with(|a| a.active = h); // so fast scrolling goes on from here
                bring(h);
            }
        }
        Hit::Volume => drop(with(|a| a.audio.as_ref().map(|s| s.step(if up { 2 } else { -2 })))),
        Hit::None | Hit::Song | Hit::Previous | Hit::Play | Hit::Next => volume_key(if up { VK_VOLUME_UP.0 } else { VK_VOLUME_DOWN.0 }),
        _ => {}
    }
}

// ---------- dragging files over the bar ----------

pub fn drag_began(files: bool) {
    with(|a| a.guest = Some(files));
}

/// Something is held over the bar here. True if it may be dropped.
pub fn drag_over(x: i32, y: i32) -> bool {
    let (hwnd, r) = (BAR.get(), bar_place());
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_LEFT);
    }
    with(|a| {
        let hit = a.hit(x - r.left, y - r.top);
        if a.hover != hit {
            a.hover = hit;
            a.redraw();
            unsafe {
                SetTimer(Some(hwnd), TIMER_SPRING, 450, None);
            }
        }
        let fits = match hit {
            Hit::App(i) => a.groups.get(i).is_some_and(|g| g.key.to_lowercase().ends_with(".exe")),
            Hit::None | Hit::Start => true,
            _ => false,
        };
        fits && a.guest == Some(true)
    }) == Some(true)
}

pub fn drag_ended() {
    let hwnd = BAR.get();
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_SPRING);
        SetTimer(Some(hwnd), TIMER_LEFT, 30, None);
    }
}

pub fn dropped(x: i32, y: i32, files: Vec<String>) {
    let r = bar_place();
    let app = with(|a| match a.hit(x - r.left, y - r.top) {
        Hit::App(i) => a.groups.get(i).map(|g| g.key.clone()),
        _ => None,
    });
    match app.flatten() {
        Some(key) => {
            let all: Vec<String> = files.iter().map(|f| format!("\"{f}\"")).collect();
            apps::launch_with(&key, &all.join(" "));
        }
        None => files.iter().take(10).for_each(|f| set_pinned(&apps::as_pin(f), true)),
    }
}

fn middle_click(hit: Hit) {
    if hit == Hit::Volume {
        toggle_mute();
    }
    if hit == Hit::Song {
        open_player();
    }
    if let Hit::App(i) = hit {
        if let Some(Some(key)) = with(|a| a.groups.get(i).map(|g| g.key.clone())) {
            apps::launch(&key);
        }
    }
}

fn right_click(hwnd: HWND, hit: Hit) {
    panel::close();
    if hit == Hit::Timer {
        return timer_menu(hwnd);
    }
    if let Hit::App(i) = hit {
        let Some(Some((key, name, pinned, windows))) =
            with(|a| a.groups.get(i).map(|g| (g.key.clone(), g.name.clone(), g.pinned, g.windows.clone())))
        else {
            return;
        };
        let mut items = window_items(&windows);
        if !items.is_empty() {
            items.push((0, String::new()));
        }
        // What was opened with this app lately, or the usual folders.
        let files: Vec<String> = if key.to_lowercase().ends_with("\\explorer.exe") {
            apps::user_folders()
        } else {
            // By name: the same program can be in more than one place.
            let name = |p: &str| p.rsplit('\\').next().unwrap_or("").to_lowercase();
            let mine = name(&key);
            let is_it = |exe: &str, id: &str| (!exe.is_empty() && name(exe) == mine) || (!id.is_empty() && apps::same(&key, &format!("app:{id}")));
            with(|a| a.opened.iter().filter(|o| is_it(&o.1, &o.2)).take(7).map(|o| o.0.clone()).collect()).unwrap_or_default()
        };
        for (i, f) in files.iter().enumerate() {
            let name = f.rsplit('\\').next().unwrap_or(f);
            items.push((RECENT_FILE + i, name.chars().take(50).collect()));
        }
        if !files.is_empty() {
            items.push((0, String::new()));
        }
        items.push((1, if windows.is_empty() { format!("Open {name}") } else { "New window".into() }));
        let private = apps::private_window(&key);
        if let Some((label, _)) = private {
            items.push((4, label.into()));
        }
        let program = !key.starts_with("app:") && key.to_lowercase().ends_with(".exe");
        let explorer = key.to_lowercase().ends_with("\\explorer.exe");
        if program && !explorer {
            items.push((5, "Run as administrator".into()));
            items.push((6, "Show in folder".into()));
        }
        items.push((0, String::new()));
        items.push((2, if pinned { "Remove from taskbar" } else { "Keep on taskbar" }.into()));
        if !windows.is_empty() {
            items.push((3, if windows.len() > 1 { "Close all windows" } else { "Close window" }.into()));
            if program && !explorer {
                items.push((7, "Force quit".into()));
            }
        }
        match menu::run(hwnd, &items) {
            1 => apps::launch(&key),
            2 => {
                set_pinned(&apps::as_pin(&key), !pinned);
            }
            3 => {
                for h in windows {
                    unsafe {
                        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
            }
            4 => {
                if let Some((_, how)) = private {
                    apps::launch_with(&key, how);
                }
            }
            5 => apps::launch_as_admin(&key),
            6 => apps::show_in_folder(&key),
            7 => apps::force_quit(&windows),
            id if id >= RECENT_FILE => {
                if let Some(f) = files.get(id - RECENT_FILE) {
                    apps::launch(f);
                }
            }
            id if id >= FIRST_WINDOW => {
                if let Some(h) = windows.get(id - FIRST_WINDOW) {
                    activate(*h);
                }
            }
            _ => {}
        }
        return;
    }
    let Some(s) = settings() else { return };
    let glass = theme::STYLE.load(Ordering::Relaxed);
    let palette = s.palette as usize % theme::PALETTES.len();
    let blurred = if theme::windows_blur_on() { "Blurred glass" } else { "Blurred glass (needs Windows transparency on)" };
    let sub = |name: &str| (0, format!("{SUB}{name}"));
    let end = || (0, END.to_string());
    let mut items = vec![];
    if let Some(v) = update::waiting() {
        items.extend([(36, format!("Update to LightBar {v}")), (0, String::new())]);
    }
    items.push(sub("Glass"));
    items.extend([(10, tick(glass == theme::BLURRED, blurred)), (11, tick(glass == theme::CLEAR, "Clear glass")), (12, tick(glass == theme::SOLID, "Solid"))]);
    items.extend([end(), sub("Colors")]);
    items.extend(theme::PALETTES.iter().enumerate().map(|(i, p)| (20 + i, tick(i == palette, p.0))));
    items.extend([
        end(),
        sub("Show"),
        (4, tick(s.weather, "Weather")),
        (6, tick(s.stats, "CPU and RAM")),
        (7, tick(s.music, "Music")),
        (32, tick(s.previews, "Window previews")),
        (35, tick(s.levels, "Volume and brightness popup")),
        end(),
        (0, String::new()),
        (42, "Add apps to the taskbar...".into()),
        (40, tick(s.auto_hide, "Hide when not in use")),
        (1, if s.top { "Move bar to bottom" } else { "Move bar to top" }.to_string()),
        (0, String::new()),
        (41, "Settings...".into()),
        (2, "Task Manager".into()),
        (3, "Exit LightBar".into()),
    ]);
    match menu::run(hwnd, &items) {
        0 => {}
        41 => start::open_settings(false),
        42 => start::open_settings(true),
        id => command(id),
    }
}

/// Everything that can be switched, from the bar's own menu or from the
/// settings page.
pub fn command(id: usize) {
    let hwnd = BAR.get();
    let Some((s, dpi)) = with(|a| (a.settings.clone(), a.dpi)) else { return };
    let Settings { top, weather, stats, music, previews, levels, clipboard: clips, .. } = s;
    let change = |f: &dyn Fn(&mut App)| {
        with(|a| {
            f(a);
            a.settings.save();
            a.redraw();
        });
    };
    match id {
        1 => {
            change(&|a| a.settings.top = !top);
            dock(hwnd);
        }
        2 => apps::launch("taskmgr.exe"),
        3 => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        4 => {
            change(&|a| a.settings.weather = !weather);
            update_weather(hwnd);
        }
        5 => start::ask_city(dpi, top),
        6 => {
            change(&|a| a.settings.stats = !stats);
            start_stats(hwnd);
        }
        7 => change(&|a| a.settings.music = !music),
        8 => change(&|a| {
            a.settings.animations = !a.settings.animations;
            anim::ON.store(a.settings.animations, Ordering::Relaxed);
        }),
        32 => change(&|a| a.settings.previews = !previews),
        36 => update_now(),
        40 => {
            change(&|a| a.settings.auto_hide = !s.auto_hide);
            dock(hwnd);
            reveal();
            unsafe {
                SetTimer(Some(hwnd), TIMER_AWAY, 150, None);
            }
        }
        43 => change(&|a| a.settings.left = !s.left),
        37 => {
            let on = !update::ON.load(Ordering::Relaxed);
            update::ON.store(on, Ordering::Relaxed);
            change(&|a| a.settings.updates = on);
        }
        35 => change(&|a| {
            a.settings.levels = !levels;
            share_keys(a);
        }),
        33 => {
            change(&|a| a.settings.clipboard = !clips);
            clipboard::ON.store(!clips, Ordering::Relaxed);
            clipboard::clear();
        }
        34 => {
            let on = !winkey::ON.load(Ordering::Relaxed);
            winkey::ON.store(on, Ordering::Relaxed);
            change(&|a| a.settings.win_key = on);
        }
        30 => {
            let on = !taskbar::is_hidden();
            if on {
                start_replacing(hwnd);
            } else {
                stop_replacing();
            }
            change(&|a| a.settings.replace = on);
            dock(hwnd);
            unsafe {
                SetTimer(Some(hwnd), TIMER_DOCK, 1500, None);
            }
        }
        9 => install::set_start_with_windows(!install::starts_with_windows()),
        id if id >= 10 => {
            if id >= 20 {
                theme::PALETTE.store((id - 20) as u8, Ordering::Relaxed);
            } else {
                theme::STYLE.store((id - 10) as u8, Ordering::Relaxed);
            }
            change(&|a| {
                a.settings.glass = theme::STYLE.load(Ordering::Relaxed);
                a.settings.palette = theme::PALETTE.load(Ordering::Relaxed);
                a.theme = Theme::read();
                a.theme.apply(a.hwnd, false);
                let _ = a.wallpaper.send(());
            });
        }
        _ => {}
    }
}

// ---------- tooltip ----------

fn tool(hwnd: HWND, text: &mut [u16]) -> TTTOOLINFOW {
    TTTOOLINFOW {
        // Size without the last field: required by the default (v5) common controls.
        cbSize: (size_of::<TTTOOLINFOW>() - size_of::<*mut ()>()) as u32,
        uFlags: TTF_IDISHWND | TTF_SUBCLASS,
        hwnd,
        uId: hwnd.0 as usize,
        lpszText: PWSTR(text.as_mut_ptr()),
        ..Default::default()
    }
}

fn set_tip(hwnd: HWND, tip: HWND, text: &str, restart: bool) {
    let mut t: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let info = tool(hwnd, &mut t);
    unsafe {
        if restart {
            SendMessageW(tip, TTM_POP, None, None);
        }
        SendMessageW(tip, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&info as *const _ as isize)));
    }
}

fn set_hover(hwnd: HWND, hit: Hit) {
    let changed = with(|a| {
        if a.hover == hit {
            return None;
        }
        a.hover = hit;
        a.redraw();
        Some((a.tip, a.tooltip(hit)))
    });
    if let Some(Some((tip, text))) = changed {
        tell_tray(hit, WM_MOUSEMOVE);
        set_tip(hwnd, tip, &text, true);
        with(|a| a.no_preview = None);
        // Wait a moment first, unless previews are already showing.
        let open = panel::previewing().is_some();
        unsafe {
            SetTimer(Some(hwnd), TIMER_HOVER, if open { 60 } else { 380 }, None);
        }
    }
}

// ---------- window procedure ----------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    let hit = || with(|a| a.hit(x, y)).unwrap_or(Hit::None);
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let moving = with(|a| a.paint(dc));
            let _ = EndPaint(hwnd, &ps);
            if slide(hwnd) && moving == Some(true) {
                anim::next_frame(hwnd);
            }
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut t);
            if with(|a| a.away) == Some(true) {
                reveal(); // it was just leaving
            }
            let dragging = with(|a| {
                let far = a.px(6);
                let d = a.drag.as_mut()?;
                if !d.moving && (x - d.start).abs() > far {
                    d.moving = true;
                    a.pressed = Hit::None;
                    a.hover = Hit::None;
                }
                let moving = a.drag.as_ref().is_some_and(|d| d.moving);
                if moving {
                    a.drag_to(x);
                }
                moving.then_some(())
            });
            if dragging.flatten().is_some() {
                panel::close();
                return LRESULT(0);
            }
            set_hover(hwnd, hit());
        }
        // Between the bar and the line at the edge it hasn't really left.
        WM_MOUSELEAVE if on_bar_or_edge() => {}
        WM_MOUSELEAVE => {
            with(|a| a.pressed = Hit::None);
            set_hover(hwnd, Hit::None);
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let h = hit();
            tell_tray(h, WM_LBUTTONDOWN);
            with(|a| {
                a.pressed = h;
                if let Hit::App(i) = h {
                    let left = a.layout.iter().find(|l| l.0 == h).map_or(0, |l| l.1.left);
                    a.drag = Some(Drag { key: a.groups[i].key.clone(), start: x, grab: (x - left) as f32, x: x as f32, moving: false });
                }
                a.redraw();
            });
            if matches!(h, Hit::App(_)) {
                SetCapture(hwnd); // keep following the mouse outside the bar
            }
        }
        // Something else took the mouse: leave the app where it got to.
        WM_CAPTURECHANGED => drop(with(|a| {
            a.drag = None;
            a.redraw();
        })),
        WM_LBUTTONUP => {
            let h = hit();
            let dropped = with(|a| {
                let moved = a.drag.take().is_some_and(|d| d.moving);
                if moved {
                    a.settings.pins = a.groups.iter().filter(|g| g.pinned).map(|g| g.key.clone()).collect();
                    a.settings.save();
                }
                moved
            });
            if matches!(GetCapture(), c if c == hwnd) {
                let _ = ReleaseCapture();
            }
            if dropped == Some(true) {
                return LRESULT(0);
            }
            let was = with(|a| {
                a.redraw();
                std::mem::replace(&mut a.pressed, Hit::None)
            });
            if was == Some(h) && !tell_tray(h, WM_LBUTTONUP) {
                left_click(hwnd, h);
            }
        }
        WM_MBUTTONUP => middle_click(hit()),
        WM_RBUTTONDOWN => {
            tell_tray(hit(), WM_RBUTTONDOWN);
            with(|a| a.loader.send(loader::Job::Opened).ok());
        }
        WM_RBUTTONUP => {
            let h = hit();
            if !tell_tray(h, WM_RBUTTONUP) {
                right_click(hwnd, h);
            }
        }
        WM_MOUSEWHEEL => {
            // Wheel coordinates are screen-relative, so use the hovered item instead.
            let up = (wp.0 >> 16) as i16 > 0;
            wheel(up);
        }
        WM_VOLUME => {
            // Keep the percentage in the tooltip live while scrolling.
            let tip = with(|a| {
                a.volume = a.audio.as_ref().and_then(|s| s.get());
                a.redraw();
                (a.hover == Hit::Volume).then(|| (a.tip, a.tooltip(Hit::Volume)))
            });
            if let Some(Some((tip, text))) = tip {
                set_tip(hwnd, tip, &text, false);
            }
            let now = with(|a| a.volume).flatten();
            panel::update_volume(now);
        }
        WM_AUDIO_DEVICE => {
            with(|a| {
                if let Some(s) = &mut a.audio {
                    s.reconnect();
                }
                a.volume = a.audio.as_ref().and_then(|s| s.get());
                share_keys(a);
                a.redraw();
            });
        }
        WM_TIMER if wp.0 == TIMER_CLOCK => {
            taskbar::keep_hidden();
            start_clock(hwnd);
            watch_edge();
            with(|a| {
                a.battery = battery();
                a.redraw();
            });
        }
        WM_TIMER if wp.0 == TIMER_SPRING => {
            // Held over an app for a moment: show its window, to drop it there.
            let _ = KillTimer(Some(hwnd), TIMER_SPRING);
            let windows = with(|a| match a.hover {
                Hit::App(i) if a.guest.is_some() => a.groups.get(i).map(|g| g.windows.clone()),
                _ => None,
            });
            if let Some(Some(w)) = windows {
                if !w.is_empty() {
                    bring(last_used(&w));
                }
            }
        }
        WM_TIMER if wp.0 == TIMER_LEFT => {
            let _ = KillTimer(Some(hwnd), TIMER_LEFT);
            with(|a| {
                a.guest = None;
                a.hover = Hit::None;
                a.redraw();
            });
        }
        WM_TIMER if wp.0 == TIMER_AWAY => leave_soon(hwnd),
        WM_TIMER if wp.0 == TIMER_DOCK => {
            let _ = KillTimer(Some(hwnd), TIMER_DOCK);
            dock(hwnd);
        }
        WM_TIMER if wp.0 == TIMER_HOVER => {
            let _ = KillTimer(Some(hwnd), TIMER_HOVER);
            let app = with(|a| match a.hover {
                Hit::App(i) if a.groups.get(i).is_some_and(|g| a.no_preview.as_ref() != Some(&g.key)) => Some(i),
                _ => None,
            });
            // Leave other open panels alone.
            if let (Some(Some(i)), None | Some(Kind::Previews)) = (app, panel::showing()) {
                show_previews(i);
            }
        }
        WM_TIMER if wp.0 == TIMER_COUNT => count_down(hwnd),
        WM_TIMER if wp.0 == TIMER_PASTE => paste(hwnd),
        WM_TIMER if wp.0 == TIMER_ALERT => {
            // Ring again until someone notices, for a while.
            thread_local!(static RINGS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
            let still = panel::showing() == Some(Kind::Alert);
            if still && RINGS.get() < 8 {
                RINGS.set(RINGS.get() + 1);
                ring();
            } else {
                RINGS.set(0);
                let _ = KillTimer(Some(hwnd), TIMER_ALERT);
                let _ = windows::Win32::Media::Audio::PlaySoundW(None, None, Default::default());
                if still {
                    panel::close();
                }
            }
        }
        WM_UPDATE if wp.0 == 1 => offer_update(hwnd),
        WM_UPDATE => show_update(update::waiting().unwrap_or_default(), Stage::Failed),
        WM_TIMER if wp.0 == TIMER_OFFER => {
            let _ = KillTimer(Some(hwnd), TIMER_OFFER);
            // Not answered: it stays in the right-click menu. Not shown yet: now.
            if panel::showing() == Some(Kind::Update) {
                panel::close();
            } else if !OFFERED.get() {
                offer_update(hwnd);
            }
        }
        WM_CLIPBOARDUPDATE => {
            SetTimer(Some(hwnd), TIMER_CLIP, 60, None); // let the app finish first
        }
        WM_TIMER if wp.0 == TIMER_CLIP => {
            if clipboard::read(hwnd) {
                let _ = KillTimer(Some(hwnd), TIMER_CLIP);
            }
        }
        WM_WIN_KEY if (0x31..=0x39).contains(&wp.0) => go_to(wp.0 - 0x31, lp.0 != 0),
        WM_WIN_KEY if wp.0 != 0 && wp.0 != 0x53 => volume_key(wp.0 as u16),
        // The bar goes behind full-screen windows; show it with the menu.
        WM_WIN_KEY => {
            if let Some((dpi, top)) = with(|a| (a.dpi, a.settings.top)) {
                start::toggle(dpi, top);
            }
        }
        WM_TRAY => {
            let mut change = *Box::from_raw(lp.0 as *mut tray::Change);
            with(|a| {
                change.fit(a.px(16));
                if tray::apply(&mut a.tray, change) {
                    a.redraw();
                }
            });
        }
        WM_NETWORK => {
            let now = Network::now();
            with(|a| {
                if a.network != now {
                    a.network = now;
                    a.redraw();
                }
            });
            if panel::showing() == Some(Kind::Quick) {
                quick::send(quick::Cmd::Load);
            }
        }
        WM_QUICK => {
            let state = *Box::from_raw(lp.0 as *mut quick::State);
            let more = with(|a| {
                a.quick = state.clone();
                (a.network == Network::Cable, a.battery)
            });
            if let Some((cable, battery)) = more {
                panel::update_quick(&state, cable, battery);
            }
        }
        WM_BRIGHTNESS => {
            let more = with(|a| {
                a.quick.brightness = Some(wp.0 as f32 / 100.0);
                (a.quick.clone(), a.network == Network::Cable, a.battery, a.settings.levels && !a.fullscreen)
            });
            if let Some((state, cable, battery, levels)) = more {
                panel::update_quick(&state, cable, battery);
                if levels {
                    show_level(osd::What::Brightness, wp.0 as u32, false);
                }
            }
        }
        // Signing out or shutting down: leave the taskbar as we found it.
        WM_ENDSESSION if wp.0 != 0 && taskbar::is_hidden() => stop_replacing(),
        WM_TIMER if wp.0 == TIMER_CHECK => {
            // Not in the middle of a movement; the timer simply tries again.
            if with(|a| (!a.frames.moving).then(|| a.refresh())).flatten().is_some() {
                let _ = KillTimer(Some(hwnd), TIMER_CHECK);
            }
        }
        WM_LOADED => {
            let done = *Box::from_raw(lp.0 as *mut loader::Done);
            if let loader::Done::Opened(files) = done {
                with(|a| a.opened = files);
            } else if let loader::Done::App { key, name, icon } = done {
                with(|a| {
                    a.waiting.retain(|k| *k != key);
                    if let Some(g) = a.groups.iter_mut().find(|g| g.key == key) {
                        g.name = name.clone();
                        a.names.insert(key.clone(), name);
                        if let Some(rgb) = icon.as_ref().and_then(vinyl::main_color) {
                            a.colors.insert(key.clone(), rgb);
                        }
                        a.icons.insert(key, icon);
                        a.redraw();
                    }
                });
            }
        }
        WM_TIMER if wp.0 == TIMER_REFRESH => {
            // If the state is busy right now, the timer simply fires again.
            if with(|a| a.refresh()).is_some() {
                let _ = KillTimer(Some(hwnd), TIMER_REFRESH);
            }
        }
        WM_TIMER if wp.0 == TIMER_STATS => {
            taskbar::keep_hidden();
            taskbar::check_front();
            watch_edge();
            drop_dead_icons();
            let tip = with(|a| {
                // Nobody can see the bar during a full-screen game, so rest.
                if a.fullscreen || a.away || !a.stats.update() {
                    return None;
                }
                a.redraw();
                (a.hover == Hit::Stats).then(|| (a.tip, a.tooltip(Hit::Stats)))
            });
            if let Some(Some((tip, text))) = tip {
                set_tip(hwnd, tip, &text, false);
            }
        }
        WM_TIMER if wp.0 == TIMER_WEATHER => update_weather(hwnd),
        WM_MEDIA => {
            let update = *Box::from_raw(lp.0 as *mut Update);
            with(|a| {
                match update {
                    Update::Track(t) => {
                        let name = |t: &Option<Track>| t.as_ref().map(|t| t.title.clone());
                        if name(&t) != name(&a.track) {
                            a.song_shown = Spring::new(0.0); // fade the new song in
                        }
                        a.track = t;
                    }
                    Update::Playing(p) => a.track.iter_mut().for_each(|t| t.playing = p),
                    Update::Place(p) => {
                        a.place = p;
                        return;
                    }
                }
                a.redraw();
            });
            panel::update_player(song());
            start::update_song();
        }
        WM_WEATHER => {
            let got = *Box::from_raw(lp.0 as *mut Option<Weather>);
            // Every half hour, or again in a minute if there was no internet.
            SetTimer(Some(hwnd), TIMER_WEATHER, if got.is_some() { 30 * 60_000 } else { 60_000 }, None);
            with(|a| {
                if got.as_ref().is_some_and(|w| w.city == a.settings.city) {
                    a.weather = got;
                    a.redraw();
                }
            });
            if let Some(Some(w)) = with(|a| a.weather.clone()) {
                panel::update_weather(&w);
            }
        }
        WM_TIMECHANGE | WM_POWERBROADCAST => {
            if msg == WM_POWERBROADCAST && wp.0 as u32 == PBT_APMRESUMEAUTOMATIC {
                SetTimer(Some(hwnd), TIMER_WEATHER, 5_000, None); // let Wi-Fi reconnect
            }
            start_clock(hwnd);
            with(|a| {
                a.battery = battery();
                a.redraw();
            });
            return LRESULT(1);
        }
        WM_WALLPAPER | WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            with(|a| {
                a.theme = Theme::read();
                a.theme.apply(hwnd, false);
                if msg == WM_SETTINGCHANGE {
                    let _ = a.wallpaper.send(()); // it may be a new wallpaper
                }
                a.redraw();
            });
        }
        WM_DPICHANGED => {
            with(|a| {
                a.dpi = (wp.0 & 0xffff) as i32;
                a.make_fonts();
                a.icons.clear();
                a.asked_px.clear();
                a.find_spotify();
                let _ = a.player.send(Cmd::ArtSize(a.px(ART), a.px(panel::COVER)));
            });
            dock(hwnd);
            refresh_soon(hwnd);
        }
        WM_DISPLAYCHANGE => dock(hwnd),
        WM_APPBAR => match wp.0 as u32 {
            ABN_POSCHANGED => dock(hwnd),
            ABN_FULLSCREENAPP => {
                with(|a| a.fullscreen = lp.0 != 0);
                install::BUSY.store(lp.0 != 0, Ordering::Relaxed);
                // Get out of the way of games and full-screen video.
                let after = if lp.0 != 0 && !start::is_open() { HWND_BOTTOM } else { HWND_TOPMOST };
                let _ = SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                watch_edge();
            }
            _ => {}
        },
        WM_DESTROY => {
            SHAppBarMessage(ABM_REMOVE, &mut appbar(hwnd));
            let _ = DeregisterShellHookWindow(hwnd);
            PostQuitMessage(0);
        }
        m if Some(&m) == SHELLHOOK.get() => {
            let (code, h) = (wp.0 as u32, HWND(lp.0 as _));
            taskbar::keep_hidden();
            match code {
                HSHELL_LANGUAGE_CHANGED => {
                    with(|a| {
                        a.language = network::language();
                        a.redraw();
                    });
                }
                HSHELL_WINDOWACTIVATED | HSHELL_RUDEAPPACTIVATED => {
                    with(|a| {
                        a.language = network::language();
                        a.active = h;
                        a.flashing.retain(|f| *f != h);
                        for g in &mut a.groups {
                            g.attention &= g.windows.iter().any(|w| a.flashing.contains(w));
                        }
                        a.redraw(); // start gliding right away
                    });
                    watch_edge();
                    refresh_later(hwnd);
                }
                HSHELL_REDRAW => {
                    // The title changed, perhaps the number of messages in it.
                    with(|a| {
                        if a.groups.iter_mut().find(|g| g.windows.contains(&h)).is_some_and(|g| g.count()) {
                            a.redraw();
                        }
                    });
                }
                HSHELL_FLASH => {
                    with(|a| {
                        if a.active != h && !a.flashing.contains(&h) {
                            a.flashing.push(h);
                        }
                    });
                    refresh_soon(hwnd);
                }
                HSHELL_WINDOWCREATED | HSHELL_WINDOWDESTROYED | HSHELL_WINDOWREPLACED => refresh_soon(hwnd),
                _ => {}
            }
        }
        // Explorer restarted, so our reserved strip has to be claimed again.
        m if Some(&m) == TASKBAR_CREATED.get() => {
            // Our own request to other apps comes back to us as well.
            if with(|a| a.asked.is_some_and(|t| t.elapsed().as_secs() < 5)) == Some(true) {
                return LRESULT(0);
            }
            if with(|a| a.settings.replace) == Some(true) {
                start_replacing(hwnd);
            }
            register(hwnd);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

fn main() -> windows::core::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if let [_, what, id] = &args[..] {
        if what == "--guard" {
            taskbar::guard(id.parse().unwrap_or(0));
            return Ok(());
        }
    }
    if args.get(1).is_some_and(|a| a == "--uninstall") {
        install::uninstall();
        return Ok(());
    }
    if install::set_up() {
        return Ok(());
    }
    unsafe {
        // Only one bar at a time: a newly started copy takes over from the old one.
        let one = CreateMutexW(None, true, w!("LightBar.SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(old) = FindWindowW(w!("LightBarWindow"), None) {
                let _ = PostMessageW(Some(old), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            if WaitForSingleObject(one, 5000) == WAIT_TIMEOUT {
                return Ok(());
            }
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        windows::Win32::System::Ole::OleInitialize(None)?;
        // This thread does very little, but its frames should be on time.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        theme::dark_menus();
        let _ = SHELLHOOK.set(RegisterWindowMessageW(w!("SHELLHOOK")));
        let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));

        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("LightBarWindow");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        });
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(ex, class, w!("LightBar"), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None)?;

        let tip = CreateWindowExW(
            WS_EX_TOPMOST, TOOLTIPS_CLASSW, None, WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX | TTS_NOANIMATE | TTS_NOFADE),
            0, 0, 0, 0, Some(hwnd), None, Some(inst), None,
        )?;
        let info = tool(hwnd, &mut [0u16]);
        SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&info as *const _ as isize)));

        // No outline, and a bit of breathing room.
        let style = GetWindowLongPtrW(tip, GWL_STYLE) & !(WS_BORDER.0 as isize);
        SetWindowLongPtrW(tip, GWL_STYLE, style);
        let margin = RECT { left: 8, top: 5, right: 8, bottom: 5 };
        SendMessageW(tip, TTM_SETMARGIN, None, Some(LPARAM(&margin as *const _ as isize)));
        // Plain dark tooltip to match (colours are 0xBBGGRR).
        SendMessageW(tip, TTM_SETTIPBKCOLOR, Some(WPARAM(0x2D2A2A)), None);
        SendMessageW(tip, TTM_SETTIPTEXTCOLOR, Some(WPARAM(0xF7F5F5)), None);

        let mut app = App {
            hwnd,
            tip,
            dpi: GetDpiForWindow(hwnd).max(96) as i32,
            canvas: None,
            text: HFONT::default(),
            glyph: HFONT::default(),
            small: HFONT::default(),
            tiny: HFONT::default(),
            theme: Theme::read(),
            settings: Settings::load(),
            groups: vec![],
            names: HashMap::new(),
            icons: HashMap::new(),
            keys: KeyCache::default(),
            active: GetForegroundWindow(),
            flashing: vec![],
            layout: vec![],
            hover: Hit::None,
            pressed: Hit::None,
            audio: Audio::new(hwnd, WM_VOLUME, WM_AUDIO_DEVICE),
            stats: Stats::default(),
            weather: None,
            track: None,
            place: None,
            quick: Default::default(),
            player: std::sync::mpsc::channel().0,
            spotify: None,
            wallpaper: wallpaper::start(hwnd, WM_WALLPAPER),
            fullscreen: false,
            frames: anim::Frames::new("bar"),
            motion: HashMap::new(),
            glide: Default::default(),
            wash: None,
            song_shown: Spring::new(1.0),
            volume: None,
            battery: battery(),
            network: Network::now(),
            language: network::language(),
            tray: vec![],
            tray_open: false,
            tray_w: Spring::new(0.0),
            asked: None,
            loader: loader::start(hwnd, WM_LOADED),
            waiting: vec![],
            drag: None,
            timers: timers::load(),
            no_preview: None,
            paste_to: HWND::default(),
            pinned: vec![],
            asked_px: HashMap::new(),
            away: false,
            out: Spring::new(1.0),
            edge: HWND::default(),
            colors: HashMap::new(),
            opened: vec![],
            guest: None,
        };
        theme::STYLE.store(app.settings.glass, Ordering::Relaxed);
        theme::PALETTE.store(app.settings.palette, Ordering::Relaxed);
        anim::ON.store(app.settings.animations, Ordering::Relaxed);
        app.theme = Theme::read();
        app.theme.apply(hwnd, false);
        app.make_fonts();
        app.player = media::start(hwnd, WM_MEDIA, (app.px(ART), app.px(panel::COVER)));
        app.find_spotify();
        app.volume = app.audio.as_ref().and_then(|s| s.get());
        app.pinned = app.settings.pins.iter().map(|p| apps::as_pin(p)).collect();
        app.refresh();
        BAR.set(hwnd);
        app.edge = make_edge(inst)?;
        dropping::accept(hwnd, false);
        dropping::accept(app.edge, true);
        let _ = app.loader.send(loader::Job::Opened);
        APP.with(|a| *a.borrow_mut() = Some(app));

        start::create(hwnd, inst)?;
        panel::create(inst)?;
        osd::create(inst)?;
        quick::start(hwnd, WM_QUICK, WM_BRIGHTNESS);
        with(|a| {
            clipboard::ON.store(a.settings.clipboard, Ordering::Relaxed);
            winkey::ON.store(a.settings.win_key, Ordering::Relaxed);
            share_keys(a);
            update::ON.store(a.settings.updates, Ordering::Relaxed);
            if !a.timers.is_empty() {
                SetTimer(Some(hwnd), TIMER_COUNT, 250, None);
            }
        });
        let _ = AddClipboardFormatListener(hwnd);
        winkey::start(hwnd, WM_WIN_KEY);
        if with(|a| a.settings.replace) == Some(true) {
            start_replacing(hwnd);
        }
        register(hwnd);
        network::watch::<WM_NETWORK>(hwnd);
        let _ = RegisterShellHookWindow(hwnd);
        let _ = RegisterPowerSettingNotification(hwnd.into(), &GUID_BATTERY_PERCENTAGE_REMAINING, DEVICE_NOTIFY_WINDOW_HANDLE);
        start_clock(hwnd);
        start_stats(hwnd);
        update_weather(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        if with(|a| a.settings.auto_hide) == Some(true) {
            SetTimer(Some(hwnd), TIMER_AWAY, 150, None);
        }
        install::add_shortcuts();
        install::register();
        install::watch_for_updates();
        update::start(hwnd, WM_UPDATE);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

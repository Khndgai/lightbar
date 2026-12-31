//! The small glass window that pops up from the bar: window previews, volume
//! mixer, now playing, quick settings, calendar, weather forecast and finished
//! timers. One at a time.
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::{mpsc::Sender, Arc},
};

use windows::{
    core::{w, HSTRING},
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::SystemServices::MK_LBUTTON,
        UI::{Controls::WM_MOUSELEAVE, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

use crate::{
    anim::{self, Frames, Spring},
    apps::{self, Icon, Key},
    audio::Mixer,
    canvas::{inside, lerp, make_font, rect, Canvas},
    dates,
    loader::{self, Done, Job},
    media::{Cmd, Place, Repeat},
    osd,
    quick::{self, State},
    theme::Theme,
    weather::{self, Weather},
};

const WM_LOADED: u32 = WM_APP + 11;
const TIMER_POLL: usize = 1;
const TIMER_AWAY: usize = 2;

/// Which panel, for telling whether a click should open or close it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Previews,
    Mixer,
    Player,
    Quick,
    Calendar,
    Forecast,
    Alert,
    Update,
}

pub enum View {
    Previews { key: Key, cards: Vec<Card> },
    Mixer(Mixer),
    Player(Playing),
    Quick(Quick),
    Calendar(i32, i32),
    Forecast(Option<Box<Weather>>),
    Alert(String),
    /// A newer LightBar.
    Update(String, Stage),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stage {
    Offer,
    Working,
    Failed,
}

/// The song in the now playing panel and on the home page.
#[derive(Default, Clone)]
pub struct Playing {
    pub title: String,
    pub artist: String,
    pub cover: Option<Arc<Icon>>,
    pub playing: bool,
    pub place: Option<Place>,
}

pub struct Quick {
    pub state: State,
    pub volume: Option<(u32, bool)>,
    pub battery: Option<(u8, bool)>,
    pub cable: bool,
}

/// The large buttons in quick settings.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Tile {
    Network,
    Bluetooth,
    Night,
    Dark,
    Mic,
    Awake,
    Shot,
    More,
}

pub struct Card {
    window: HWND,
    title: String,
    live: Option<isize>, // Windows draws the picture itself
}

impl Drop for Card {
    fn drop(&mut self) {
        if let Some(t) = self.live {
            unsafe {
                let _ = DwmUnregisterThumbnail(t);
            }
        }
    }
}

/// Everything that can be clicked.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Act {
    Card(usize),
    Close(usize),
    Slider(usize),
    Mute(usize),
    Output(usize),
    Month(i32),
    ThisMonth,
    Notifications,
    City,
    Dismiss,
    Update,
    OpenPlayer,
    Shuffle,
    Previous,
    Toggle,
    Next,
    Repeat,
    Tile(Tile),
    Page(Tile),
    Settings,
}

struct Panel {
    hwnd: HWND,
    dpi: i32,
    on_top: bool,
    theme: Theme,
    fonts: [HFONT; 6], // text, small, heading, glyphs, big, larger glyphs
    canvas: Option<Canvas>,
    view: Option<View>,
    open: bool,
    anchor: i32,
    before: HWND, // the window that was in front
    spots: Vec<(Act, RECT)>,
    hot: Option<Act>,
    drag: Option<usize>, // the slider being held
    seek: Option<f32>, // where in the song it is held
    frames: Frames,
    shown: Spring,
    page: Spring,
    glow: HashMap<Act, Spring>,
    levels: Vec<Spring>,
    lit: HashMap<Tile, Spring>,
    icons: HashMap<Key, (String, Option<Icon>)>,
    waiting: HashSet<Key>,
    jobs: Sender<Job>,
}

thread_local!(static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) });

fn with<R>(f: impl FnOnce(&mut Panel) -> R) -> Option<R> {
    PANEL.with(|p| p.try_borrow_mut().ok()?.as_mut().map(f))
}

impl View {
    fn kind(&self) -> Kind {
        match self {
            View::Previews { .. } => Kind::Previews,
            View::Mixer(_) => Kind::Mixer,
            View::Player(_) => Kind::Player,
            View::Quick(_) => Kind::Quick,
            View::Calendar(..) => Kind::Calendar,
            View::Forecast(_) => Kind::Forecast,
            View::Alert(_) => Kind::Alert,
            View::Update(..) => Kind::Update,
        }
    }
    /// Those you click to open take the keyboard; the others must not
    /// interrupt what you are doing.
    fn takes_focus(&self) -> bool {
        !matches!(self, View::Previews { .. } | View::Alert(_) | View::Update(..))
    }
}

const CARD_W: i32 = 220;
const CARD_H: i32 = 166;
const HOURS: i32 = 8;
/// Album art in the now playing panel.
pub const COVER: i32 = 288;

impl Playing {
    fn length(&self) -> f64 {
        self.place.map_or(0.0, |p| p.length)
    }
}

impl Panel {
    fn px(&self, v: i32) -> i32 {
        (v * self.dpi + 48) / 96
    }

    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// How big the current view wants to be.
    fn wanted(&self) -> (i32, i32) {
        let (w, h) = match self.view.as_ref() {
            Some(View::Previews { cards, .. }) => (cards.len() as i32 * CARD_W + 12, CARD_H + 12),
            Some(View::Mixer(m)) => {
                let outputs = if m.outputs.len() > 1 { 40 + m.outputs.len() as i32 * 36 } else { 0 };
                (340, 50 + m.channels.len() as i32 * 54 + outputs + 10)
            }
            Some(View::Player(p)) => (COVER + 32, if p.length() > 0.0 { 478 } else { 440 }),
            Some(View::Quick(q)) => (340, 288 + [q.volume.is_some(), q.state.brightness.is_some()].iter().filter(|v| **v).count() as i32 * 46 + 52),
            Some(View::Calendar(..)) => (308, 372),
            Some(View::Forecast(Some(w))) => (408, 226 + w.days.len() as i32 * 34 + 14),
            Some(View::Forecast(None)) => (300, 130),
            Some(View::Alert(_)) => (320, 84),
            Some(View::Update(..)) => (340, 132),
            None => (10, 10),
        };
        (self.px(w), self.px(h))
    }

    /// Move everything one frame along.
    fn advance(&mut self) {
        let f = &mut self.frames;
        f.begin();
        f.fade(&mut self.shown, self.open, if self.open { anim::NORMAL } else { anim::QUICK });
        f.fade(&mut self.page, true, anim::NORMAL);
        for (act, _) in &self.spots {
            f.fade(self.glow.entry(*act).or_default(), self.hot == Some(*act), anim::QUICK);
        }
        let levels: Vec<f32> = match &self.view {
            Some(View::Mixer(m)) => m.channels.iter().map(|c| c.level).collect(),
            Some(View::Quick(q)) => vec![q.volume.map_or(0.0, |v| v.0 as f32 / 100.0), q.state.brightness.unwrap_or(0.0)],
            Some(View::Player(Playing { place: Some(p), .. })) if p.length > 0.0 => vec![(p.now() / p.length) as f32],
            _ => vec![],
        };
        let song = matches!(self.view, Some(View::Player(_)));
        let first = self.levels.len() != levels.len();
        self.levels.resize(levels.len(), Spring::default());
        for (i, (v, to)) in self.levels.iter_mut().zip(levels).enumerate() {
            // Sticks to the finger, and a playing song creeps along by itself.
            let to = if song { self.seek.unwrap_or(to) } else { to };
            if first || self.drag == Some(i) || (song && (v.at - to).abs() < 0.01) {
                *v = Spring::new(to);
            }
            f.ease(v, to, anim::QUICK, 0.002);
        }
    }

    /// Returns true if something is still moving.
    fn paint(&mut self, dc: HDC) -> bool {
        let mut size = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut size);
        }
        let (w, h) = (size.right, size.bottom);
        if self.canvas.as_ref().is_none_or(|c| (c.w, c.h) != (w, h)) {
            self.canvas = Canvas::new(w, h, None);
        }
        let Some(mut c) = self.canvas.take() else { return false };
        self.advance();
        let shown = self.shown.at;
        c.opacity = shown;
        c.glass(&self.theme, None);
        c.opacity = shown * self.page.at;
        c.shift = (0.0, (1.0 - shown) * self.px(if self.on_top { -18 } else { 18 }) as f32);
        let view = self.view.take();
        self.spots.clear();
        match &view {
            Some(View::Previews { key, cards }) => self.paint_previews(&mut c, key, cards),
            Some(View::Mixer(m)) => self.paint_mixer(&mut c, m, w),
            Some(View::Player(p)) => self.paint_player(&mut c, p, w),
            Some(View::Quick(q)) => self.paint_quick(&mut c, q, w, h),
            Some(View::Calendar(y, m)) => self.paint_calendar(&mut c, (*y, *m), w, h),
            Some(View::Forecast(Some(f))) => self.paint_forecast(&mut c, f, w),
            Some(View::Forecast(None)) => self.paint_no_weather(&mut c, w),
            Some(View::Alert(what)) => self.paint_alert(&mut c, what, w, h),
            Some(View::Update(version, stage)) => self.paint_update(&mut c, version, *stage, w, h),
            None => {}
        }
        self.view = view;
        c.shift = (0.0, 0.0);
        c.opacity = 1.0;
        c.show(dc);
        self.canvas = Some(c);
        self.frames.end()
    }

    fn glow(&self, a: Act) -> f32 {
        self.glow.get(&a).map_or(0.0, |s| s.at)
    }

    /// A round-cornered button with some text in it.
    fn button(&mut self, c: &mut Canvas, a: Act, r: RECT, label: &str, font: usize) {
        let t = self.theme;
        c.round(r, self.px(10) as f32, t.fg, 0.07 + 0.10 * self.glow(a));
        c.text(self.fonts[font], label, r, t.fg, DT_CENTER);
        self.spots.push((a, r));
    }

    /// The icon and proper name of an app, fetched in the background.
    fn app(&mut self, key: &str) -> (String, bool) {
        if !self.icons.contains_key(key) && self.waiting.insert(key.into()) {
            let _ = self.jobs.send(Job::App { key: key.into(), window: None, size: self.px(20) });
        }
        self.icons.get(key).map_or_else(|| (apps::short_name(key), false), |i| (i.0.clone(), i.1.is_some()))
    }

    fn paint_previews(&mut self, c: &mut Canvas, key: &str, cards: &[Card]) {
        let t = self.theme;
        let has_icon = self.app(key).1;
        for (i, card) in cards.iter().enumerate() {
            let r = rect(self.px(6 + i as i32 * CARD_W), self.px(6), self.px(CARD_W), self.px(CARD_H));
            let front = unsafe { GetForegroundWindow() } == card.window;
            c.round(r, self.px(10) as f32, t.fg, 0.10 * self.glow(Act::Card(i)).max(self.glow(Act::Close(i))) + if front { 0.06 } else { 0.0 });
            let line = rect(r.left + self.px(10), r.top + self.px(6), self.px(18), self.px(22));
            if let Some((_, Some(icon))) = self.icons.get(key).filter(|_| has_icon) {
                c.icon(icon, line);
            }
            let close = rect(r.right - self.px(30), r.top + self.px(5), self.px(24), self.px(24));
            let x = line.right + self.px(8);
            c.text(self.fonts[1], &card.title, rect(x, line.top, close.left - self.px(4) - x, self.px(22)), t.fg, DT_LEFT);
            c.round(close, self.px(7) as f32, 0xE5484D, 0.9 * self.glow(Act::Close(i)));
            c.text(self.fonts[1], "\u{2715}", close, t.fg, DT_CENTER);
            // The close button is on top, so it comes first.
            self.spots.push((Act::Close(i), close));
            self.spots.push((Act::Card(i), r));
            // Without a live picture, show the app's icon instead.
            let area = self.picture_area(i);
            c.round(area, self.px(6) as f32, 0x000000, 0.22);
            if let Some((_, Some(icon))) = self.icons.get(key) {
                c.icon_at(icon, area, 2.0);
            }
            self.place_picture(card, area, c.shift.1);
        }
    }

    fn picture_area(&self, i: usize) -> RECT {
        rect(self.px(6 + i as i32 * CARD_W + 10), self.px(6 + 34), self.px(CARD_W - 20), self.px(CARD_H - 44))
    }

    /// Fit the window's live picture into its card.
    fn place_picture(&self, card: &Card, area: RECT, dy: f32) {
        let Some(live) = card.live else { return };
        unsafe {
            let Ok(s) = DwmQueryThumbnailSourceSize(live) else { return };
            let (aw, ah) = ((area.right - area.left) as f32, (area.bottom - area.top) as f32);
            let k = (aw / s.cx.max(1) as f32).min(ah / s.cy.max(1) as f32).min(1.0);
            let (w, h) = ((s.cx as f32 * k) as i32, (s.cy as f32 * k) as i32);
            let place = rect(area.left + (aw as i32 - w) / 2, area.top + (ah as i32 - h) / 2 + dy.round() as i32, w, h);
            let how = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY | DWM_TNP_VISIBLE,
                rcDestination: place,
                opacity: (self.shown.at * self.page.at * 255.0) as u8,
                fVisible: true.into(),
                ..Default::default()
            };
            let _ = DwmUpdateThumbnailProperties(live, &how);
        }
    }

    fn paint_mixer(&mut self, c: &mut Canvas, m: &Mixer, w: i32) {
        let t = self.theme;
        let pad = self.px(16);
        c.text(self.fonts[2], "Volume", rect(pad, self.px(10), w, self.px(32)), t.fg, DT_LEFT);
        let mut y = self.px(48);
        for (i, ch) in m.channels.iter().enumerate() {
            let button = rect(pad, y + self.px(9), self.px(32), self.px(32));
            c.round(button, self.px(10) as f32, t.fg, 0.07 + 0.10 * self.glow(Act::Mute(i)));
            let level = self.levels.get(i).map_or(ch.level, |s| s.at).clamp(0.0, 1.0);
            let speaker = osd::volume_glyph(level, ch.muted);
            let name = match ch.key.as_str() {
                "" => "Everything".to_string(),
                "system" => "System sounds".into(),
                key => self.app(key).0,
            };
            match self.icons.get(&ch.key) {
                Some((_, Some(icon))) => {
                    c.opacity *= if ch.muted { 0.35 } else { 1.0 };
                    c.icon(icon, button);
                    c.opacity = self.shown.at * self.page.at;
                    if ch.muted {
                        c.text(self.fonts[3], speaker, button, t.fg, DT_CENTER);
                    }
                }
                _ => c.text(self.fonts[3], if ch.key == "system" && !ch.muted { "\u{E770}" } else { speaker }, button, t.fg, DT_CENTER),
            }
            self.spots.push((Act::Mute(i), button));

            let (x0, x1) = (button.right + self.px(14), w - pad);
            c.text(self.fonts[0], &name, rect(x0, y + self.px(4), x1 - x0 - self.px(50), self.px(20)), t.fg, DT_LEFT);
            let percent = format!("{}%", (level * 100.0).round());
            c.text(self.fonts[1], &percent, rect(x1 - self.px(50), y + self.px(4), self.px(50), self.px(20)), t.dim, DT_RIGHT);
            let grow = self.grow(i);
            osd::slider(c, &t, (x0, x1, y + self.px(34)), level, self.px(4), grow, ch.muted);
            self.spots.push((Act::Slider(i), rect(x0, y + self.px(22), x1 - x0, self.px(26))));
            y += self.px(54);
        }
        if m.outputs.len() > 1 {
            c.text(self.fonts[0], "Play through", rect(pad, y + self.px(6), w, self.px(28)), t.dim, DT_LEFT);
            y += self.px(38);
            for (i, o) in m.outputs.iter().enumerate() {
                let r = rect(self.px(10), y, w - self.px(20), self.px(34));
                if o.chosen {
                    c.fade(r, self.px(10) as f32, (t.wash[0], t.wash[1]), 0.45);
                }
                c.round(r, self.px(10) as f32, t.fg, 0.10 * self.glow(Act::Output(i)));
                c.text(self.fonts[3], if o.chosen { "\u{E73E}" } else { "\u{E7F5}" }, rect(r.left, r.top, self.px(38), self.px(34)), t.fg, DT_CENTER);
                c.text(self.fonts[0], &o.name, rect(r.left + self.px(40), r.top, r.right - r.left - self.px(48), self.px(34)), t.fg, DT_LEFT);
                self.spots.push((Act::Output(i), r));
                y += self.px(36);
            }
        }
    }

    /// How much bigger a slider's knob is while it is pointed at or held.
    fn grow(&self, i: usize) -> f32 {
        self.px(2) as f32 * self.glow(Act::Slider(i)).max((self.drag == Some(i)) as u8 as f32)
    }

    fn paint_player(&mut self, c: &mut Canvas, p: &Playing, w: i32) {
        let t = self.theme;
        let pad = self.px(16);
        let art = rect(pad, pad, w - pad * 2, w - pad * 2);
        // Text can be drawn in lines of limited height.
        let words = rect(art.left, (art.top + art.bottom) / 2 - self.px(30), art.right - art.left, self.px(60));
        match &p.cover {
            Some(icon) => c.icon(icon, art),
            None => {
                c.fade(art, self.px(20) as f32, (t.wash[0], t.wash[2]), 0.55);
                let full = c.opacity;
                c.opacity *= 1.0 - self.glow(Act::OpenPlayer);
                c.text(self.fonts[4], "\u{266A}", words, 0xFFFFFF, DT_CENTER);
                c.opacity = full;
            }
        }
        // A light veil and an arrow say the picture can be clicked.
        let hint = self.glow(Act::OpenPlayer);
        c.round(art, self.px(20) as f32, 0x000000, 0.35 * hint);
        let full = c.opacity;
        c.opacity *= hint;
        c.text(self.fonts[0], "Open player", words, 0xFFFFFF, DT_CENTER);
        c.opacity = full;
        self.spots.push((Act::OpenPlayer, art));

        let mut y = art.bottom + self.px(10);
        c.text(self.fonts[2], &p.title, rect(pad, y, w - pad * 2, self.px(28)), t.fg, DT_LEFT);
        c.text(self.fonts[0], &p.artist, rect(pad, y + self.px(28), w - pad * 2, self.px(20)), t.dim, DT_LEFT);
        y += self.px(58);
        if p.length() > 0.0 {
            let at = self.levels.first().map_or(0.0, |l| l.at);
            let grow = self.grow(0);
            osd::slider(c, &t, (pad, w - pad, y + self.px(8)), at, self.px(4), grow, false);
            let clock = |s: f64| {
                let s = s as u64;
                if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
            };
            let line = rect(pad, y + self.px(16), w - pad * 2, self.px(20));
            c.text(self.fonts[1], &clock(at as f64 * p.length()), line, t.dim, DT_LEFT);
            c.text(self.fonts[1], &clock(p.length()), line, t.dim, DT_RIGHT);
            if p.place.is_some_and(|p| p.can_seek) {
                self.spots.push((Act::Slider(0), rect(pad, y - self.px(4), w - pad * 2, self.px(24))));
            }
            y += self.px(38);
        }

        let middle = y + self.px(28);
        let place = |x: i32, s: i32| rect(x - s / 2, middle - s / 2, s, s);
        let (big, small) = (self.px(52), self.px(38));
        let play = place(w / 2, big);
        let light = |rgb| lerp(rgb, 0xFFFFFF, 0.12 + 0.12 * self.glow(Act::Toggle));
        c.fade(play, big as f32 / 2.0, (light(t.wash[0]), light(t.wash[2])), 0.95);
        c.text(self.fonts[5], if p.playing { "\u{E769}" } else { "\u{E768}" }, play, 0xFFFFFF, DT_CENTER);
        self.spots.push((Act::Toggle, play));
        let mut row = vec![(Act::Previous, -66, "\u{E892}", true), (Act::Next, 66, "\u{E893}", true)];
        if let Some(on) = p.place.and_then(|p| p.shuffle) {
            row.push((Act::Shuffle, -120, "\u{E8B1}", on));
        }
        if let Some(r) = p.place.and_then(|p| p.repeat) {
            row.push((Act::Repeat, 120, if r == Repeat::One { "\u{E8ED}" } else { "\u{E8EE}" }, r != Repeat::Off));
        }
        for (act, x, glyph, on) in row {
            let r = place(w / 2 + self.px(x), small);
            c.round(r, small as f32 / 2.0, t.fg, 0.12 * self.glow(act));
            c.opacity = full * if on { 1.0 } else { 0.45 };
            c.text(self.fonts[3], glyph, r, t.fg, DT_CENTER);
            c.opacity = full;
            // A dot shows that shuffle or repeat is on.
            if on && matches!(act, Act::Shuffle | Act::Repeat) {
                let s = self.px(4);
                c.round(rect((r.left + r.right - s) / 2, r.bottom - s, s, s), s as f32 / 2.0, lerp(t.wash[2], 0xFFFFFF, 0.3), 1.0);
            }
            self.spots.push((act, r));
        }
    }

    fn paint_quick(&mut self, c: &mut Canvas, q: &Quick, w: i32, h: i32) {
        let t = self.theme;
        let (pad, gap, tall) = (self.px(12), self.px(8), self.px(60));
        let wide = (w - pad * 2 - gap) / 2;
        let s = &q.state;
        let word = |v: Option<bool>| match v {
            Some(true) => "On",
            Some(false) => "Off",
            None => "Open settings",
        };
        let named = || s.network.clone().unwrap_or_else(|| "Not connected".into());
        // Without a Wi-Fi radio this button is about the cable.
        let (name, glyph, network) = match s.wifi {
            None => ("Ethernet", "\u{E839}", named()),
            Some(true) if !q.cable => ("Wi-Fi", "\u{E701}", named()),
            on => ("Wi-Fi", "\u{E701}", word(on).into()),
        };
        let tiles = [
            (Tile::Network, glyph, name, network, s.wifi.unwrap_or(q.cable)),
            (Tile::Bluetooth, "\u{E702}", "Bluetooth", word(s.bluetooth).into(), s.bluetooth == Some(true)),
            (Tile::Night, "\u{E708}", "Night light", word(s.night).into(), s.night == Some(true)),
            (Tile::Dark, "\u{E793}", "Dark mode", word(s.dark).into(), s.dark == Some(true)),
            (Tile::Mic, if s.mic == Some(false) { "\u{F781}" } else { "\u{E720}" }, "Microphone", if s.mic == Some(false) { "Muted" } else { word(s.mic) }.into(), s.mic == Some(true)),
            (Tile::Awake, "\u{EC32}", "Keep awake", if s.awake == Some(true) { "Won't go to sleep" } else { "Off" }.into(), s.awake == Some(true)),
            (Tile::Shot, "\u{E722}", "Screenshot", "Pick an area".into(), false),
            (Tile::More, "\u{E712}", "More", "Cast, VPN, hotspot".into(), false),
        ];
        for (i, (tile, glyph, name, under, on)) in tiles.into_iter().enumerate() {
            let r = rect(pad + i as i32 % 2 * (wide + gap), pad + i as i32 / 2 * (tall + gap), wide, tall);
            let plain = matches!(tile, Tile::More | Tile::Shot);
            let page = rect(r.right - self.px(28), r.top, self.px(28), tall);
            let lit = self.lit.entry(tile).or_insert(Spring::new(on as u8 as f32));
            self.frames.fade(lit, on, anim::NORMAL);
            let lit = lit.at;
            c.round(r, self.px(14) as f32, t.fg, 0.07 + 0.07 * self.glow(Act::Tile(tile)));
            c.fade(r, self.px(14) as f32, (t.wash[0], t.wash[1]), 0.6 * lit);
            c.text(self.fonts[3], glyph, rect(r.left + self.px(4), r.top, self.px(36), tall), t.fg, DT_CENTER);
            let x = r.left + self.px(42);
            let room = page.left - x;
            c.text(self.fonts[0], name, rect(x, r.top + self.px(11), room + if plain { self.px(24) } else { 0 }, self.px(20)), t.fg, DT_LEFT);
            c.text(self.fonts[1], &under, rect(x, r.top + self.px(31), room + if plain { self.px(24) } else { 0 }, self.px(18)), t.dim, DT_LEFT);
            if !plain {
                let dot = rect(page.left, r.top + (tall - self.px(28)) / 2, self.px(24), self.px(28));
                c.round(dot, self.px(8) as f32, t.fg, 0.14 * self.glow(Act::Page(tile)));
                c.text(self.fonts[1], "\u{203A}", dot, t.fg, DT_CENTER);
                self.spots.push((Act::Page(tile), page)); // on top, so it comes first
            }
            self.spots.push((Act::Tile(tile), r));
        }

        let mut y = pad + tall * 4 + gap * 3 + self.px(12);
        let levels = [q.volume.map(|v| (v.0 as f32 / 100.0, v.1)), s.brightness.map(|b| (b, false))];
        for (i, (level, muted)) in levels.into_iter().enumerate().filter_map(|(i, l)| Some((i, l?))) {
            let button = rect(pad, y + self.px(7), self.px(32), self.px(32));
            if i == 0 {
                c.round(button, self.px(10) as f32, t.fg, 0.07 + 0.10 * self.glow(Act::Mute(0)));
                self.spots.push((Act::Mute(0), button));
            }
            c.text(self.fonts[3], if i == 0 { osd::volume_glyph(level, muted) } else { "\u{E706}" }, button, t.fg, DT_CENTER);
            let (x0, x1) = (button.right + self.px(14), w - pad - self.px(44));
            let at = self.levels.get(i).map_or(level, |l| l.at);
            let grow = self.grow(i);
            osd::slider(c, &t, (x0, x1, y + self.px(23)), at, self.px(5), grow, muted);
            c.text(self.fonts[1], &format!("{}%", (level * 100.0).round()), rect(x1, y, w - pad - x1, self.px(46)), t.dim, DT_RIGHT);
            self.spots.push((Act::Slider(i), rect(x0, y + self.px(8), x1 - x0, self.px(30))));
            y += self.px(46);
        }

        let line = rect(pad + self.px(6), h - self.px(46), w - pad * 2 - self.px(50), self.px(34));
        if let Some((percent, charging)) = q.battery {
            c.text(self.fonts[0], &format!("Battery {percent}%{}", if charging { ", charging" } else { "" }), line, t.dim, DT_LEFT);
        }
        let gear = self.px(34);
        self.button(c, Act::Settings, rect(w - pad - gear, h - self.px(46), gear, gear), "\u{E713}", 3);
    }

    fn paint_calendar(&mut self, c: &mut Canvas, (year, month): (i32, i32), w: i32, h: i32) {
        let t = self.theme;
        let pad = self.px(14);
        let arrow = self.px(32);
        let title = rect(pad, self.px(12), w - pad * 2 - arrow * 2 - self.px(12), arrow);
        c.text(self.fonts[2], &dates::month_name(year, month), title, t.fg, DT_LEFT);
        self.spots.push((Act::ThisMonth, title));
        self.button(c, Act::Month(-1), rect(w - pad - arrow * 2 - self.px(6), self.px(12), arrow, arrow), "\u{E76B}", 3);
        self.button(c, Act::Month(1), rect(w - pad - arrow, self.px(12), arrow, arrow), "\u{E76C}", 3);
        let start = dates::first_weekday();
        let cell = (w - pad * 2) / 7;
        for i in 0..7 {
            c.text(self.fonts[1], &dates::day_name((start + i) % 7), rect(pad + i * cell, self.px(54), cell, self.px(24)), t.dim, DT_CENTER);
        }
        let before = (dates::weekday(year, month, 1) - start).rem_euclid(7);
        let (py, pm) = dates::shift_month((year, month), -1);
        let (this, last) = (dates::days_in(year, month), dates::days_in(py, pm));
        let today = dates::today();
        let row = self.px(38);
        for i in 0..42 {
            let day = i - before + 1;
            let r = rect(pad + i % 7 * cell, self.px(80) + i / 7 * row, cell, row);
            let (n, color) = if day < 1 { (last + day, None) } else if day > this { (day - this, None) } else { (day, Some(t.fg)) };
            if (year, month, day) == today {
                let s = self.px(32);
                let dot = rect((r.left + r.right - s) / 2, (r.top + r.bottom - s) / 2, s, s);
                c.fade(dot, s as f32 / 2.0, (t.wash[0], t.wash[1]), 0.95);
            }
            match color {
                Some(rgb) => c.text(self.fonts[0], &n.to_string(), r, if (year, month, day) == today { 0xFFFFFF } else { rgb }, DT_CENTER),
                None => {
                    let full = c.opacity;
                    c.opacity *= 0.4;
                    c.text(self.fonts[0], &n.to_string(), r, t.dim, DT_CENTER);
                    c.opacity = full;
                }
            }
        }
        self.button(c, Act::Notifications, rect(pad, h - self.px(50), w - pad * 2, self.px(36)), "Notifications", 0);
    }

    fn paint_no_weather(&mut self, c: &mut Canvas, w: i32) {
        let t = self.theme;
        c.text(self.fonts[0], "No weather yet. Is the city right?", rect(0, self.px(20), w, self.px(30)), t.fg, DT_CENTER);
        self.button(c, Act::City, rect(self.px(60), self.px(70), w - self.px(120), self.px(36)), "Change city", 0);
    }

    fn paint_forecast(&mut self, c: &mut Canvas, f: &Weather, w: i32) {
        let t = self.theme;
        let pad = self.px(18);
        let degrees = |v: i32| format!("{v}\u{b0}");
        weather::draw(c, f.code, f.day, pad, self.px(20), self.px(52), t.light);
        c.text(self.fonts[4], &degrees(f.temp), rect(self.px(84), self.px(14), self.px(110), self.px(62)), t.fg, DT_LEFT);
        let (x, room) = (self.px(192), w - self.px(192) - pad);
        c.text(self.fonts[0], &f.place, rect(x, self.px(18), room - self.px(40), self.px(20)), t.fg, DT_LEFT);
        c.text(self.fonts[1], &format!("{}, feels like {}", f.sky_name(), degrees(f.feels)), rect(x, self.px(40), room, self.px(20)), t.dim, DT_LEFT);
        c.text(self.fonts[1], "Open-Meteo", rect(x, self.px(58), room, self.px(18)), t.dim, DT_LEFT);
        let s = self.px(30);
        self.button(c, Act::City, rect(w - pad - s, self.px(14), s, s), "\u{E70F}", 3);

        // The coming hours
        let top = self.px(92);
        c.round(rect(self.px(12), top, w - self.px(24), self.px(108)), self.px(12) as f32, t.fg, 0.06);
        let cell = (w - self.px(32)) / HOURS;
        for (i, hour) in f.hours.iter().step_by(2).take(HOURS as usize).enumerate() {
            let x = self.px(16) + i as i32 * cell;
            let label = if i == 0 { "Now" } else { &hour.time };
            c.text(self.fonts[1], label, rect(x, top + self.px(10), cell, self.px(20)), t.dim, DT_CENTER);
            let s = self.px(24);
            weather::draw(c, hour.code, hour.day, x + (cell - s) / 2, top + self.px(40), s, t.light);
            c.text(self.fonts[0], &degrees(hour.temp), rect(x, top + self.px(76), cell, self.px(22)), t.fg, DT_CENTER);
        }

        // The week, with a bar for each day's range within the whole week's
        let low = f.days.iter().map(|d| d.low).min().unwrap_or(0);
        let high = f.days.iter().map(|d| d.high).max().unwrap_or(1).max(low + 1);
        for (i, d) in f.days.iter().enumerate() {
            let y = self.px(212) + i as i32 * self.px(34);
            let line = self.px(34);
            let name = if i == 0 { "Today".into() } else { dates::day_name(d.weekday) };
            c.text(self.fonts[0], &name, rect(pad, y, self.px(80), line), t.fg, DT_LEFT);
            let s = self.px(22);
            weather::draw(c, d.code, true, self.px(104), y + (line - s) / 2, s, t.light);
            c.text(self.fonts[0], &degrees(d.low), rect(self.px(140), y, self.px(44), line), t.dim, DT_RIGHT);
            c.text(self.fonts[0], &degrees(d.high), rect(w - pad - self.px(44), y, self.px(44), line), t.fg, DT_RIGHT);
            let (x0, x1, bar) = (self.px(196), w - pad - self.px(52), self.px(4));
            let at = |v: i32| x0 as f32 + (x1 - x0) as f32 * (v - low) as f32 / (high - low) as f32;
            let (y0, y1) = ((y + line / 2 - bar / 2) as f32, (y + line / 2 + bar - bar / 2) as f32);
            c.fade_at([x0 as f32, y0, x1 as f32, y1], bar as f32 / 2.0, (t.fg, t.fg), 0.12);
            c.fade_at([at(d.low), y0, at(d.high).max(at(d.low) + bar as f32), y1], bar as f32 / 2.0, (0x5AB0FF, 0xFFB547), 0.95);
        }
    }

    fn paint_alert(&mut self, c: &mut Canvas, what: &str, w: i32, h: i32) {
        let t = self.theme;
        let s = self.px(44);
        let dot = rect(self.px(20), (h - s) / 2, s, s);
        c.fade(dot, s as f32 / 2.0, (t.wash[0], t.wash[1]), 0.95);
        c.text(self.fonts[3], "\u{EA8F}", dot, 0xFFFFFF, DT_CENTER);
        let x = dot.right + self.px(16);
        let name = if what.is_empty() { "Your timer is done" } else { what };
        c.text(self.fonts[0], "Time's up", rect(x, h / 2 - self.px(22), w - x - self.px(12), self.px(22)), t.fg, DT_LEFT);
        c.text(self.fonts[1], name, rect(x, h / 2 + self.px(1), w - x - self.px(12), self.px(20)), t.dim, DT_LEFT);
        self.spots.push((Act::Dismiss, rect(0, 0, w, h)));
    }

    fn paint_update(&mut self, c: &mut Canvas, version: &str, stage: Stage, w: i32, h: i32) {
        let t = self.theme;
        let (pad, s) = (self.px(16), self.px(40));
        let dot = rect(pad, pad, s, s);
        c.fade(dot, self.px(12) as f32, (t.wash[0], t.wash[2]), 0.95);
        c.text(self.fonts[3], "\u{E896}", dot, 0xFFFFFF, DT_CENTER);
        let x = dot.right + self.px(14);
        let under = match stage {
            Stage::Offer => "Your settings and notes stay.",
            Stage::Working => "Downloading. It restarts by itself.",
            Stage::Failed => "That didn't work. Check your internet.",
        };
        c.text(self.fonts[0], &format!("LightBar {version} is ready"), rect(x, pad - self.px(1), w - x - pad, self.px(22)), t.fg, DT_LEFT);
        c.text(self.fonts[1], under, rect(x, pad + self.px(21), w - x - pad, self.px(20)), t.dim, DT_LEFT);
        if stage == Stage::Working {
            return;
        }
        let (gap, tall) = (self.px(8), self.px(36));
        let wide = (w - pad * 2 - gap) / 2;
        let y = h - pad - tall;
        self.button(c, Act::Dismiss, rect(pad, y, wide, tall), "Later", 0);
        let yes = rect(pad + wide + gap, y, wide, tall);
        let light = |rgb| lerp(rgb, 0xFFFFFF, 0.08 + 0.12 * self.glow(Act::Update));
        c.fade(yes, self.px(10) as f32, (light(t.wash[0]), light(t.wash[1])), 0.95);
        c.text(self.fonts[0], if stage == Stage::Failed { "Try again" } else { "Update" }, yes, 0xFFFFFF, DT_CENTER);
        self.spots.push((Act::Update, yes));
    }

    fn act_at(&self, x: i32, y: i32) -> Option<Act> {
        self.spots.iter().find(|s| inside(&s.1, x, y)).map(|s| s.0)
    }

    fn drag_to(&mut self, i: usize, x: i32) {
        let Some(r) = self.spots.iter().find(|s| s.0 == Act::Slider(i)).map(|s| s.1) else { return };
        let level = (x - r.left) as f32 / (r.right - r.left).max(1) as f32;
        self.set_level(i, level);
        self.redraw();
    }

    fn set_level(&mut self, i: usize, level: f32) {
        let level = level.clamp(0.0, 1.0);
        match &mut self.view {
            Some(View::Mixer(m)) => m.set_level(i, level),
            Some(View::Player(_)) => self.seek = Some(level),
            Some(View::Quick(q)) if i == 0 => {
                q.volume = q.volume.map(|v| ((level * 100.0).round() as u32, v.1));
                crate::set_volume(level);
            }
            Some(View::Quick(q)) => {
                q.state.brightness = Some(level);
                quick::send(quick::Cmd::Brightness(level));
            }
            _ => {}
        }
    }
}

pub fn create(inst: HINSTANCE) -> windows::core::Result<()> {
    unsafe {
        let class = w!("LightBarPanel");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        });
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(ex, class, &HSTRING::from("LightBar panel"), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None)?;
        PANEL.with(|p| {
            *p.borrow_mut() = Some(Panel {
                hwnd,
                dpi: 0,
                on_top: false,
                theme: Theme::read(),
                fonts: Default::default(),
                canvas: None,
                view: None,
                open: false,
                anchor: 0,
                before: HWND::default(),
                spots: vec![],
                hot: None,
                drag: None,
                seek: None,
                frames: Frames::new("panel"),
                shown: Spring::default(),
                page: Spring::new(1.0),
                glow: HashMap::new(),
                levels: vec![],
                lit: HashMap::new(),
                icons: HashMap::new(),
                waiting: HashSet::new(),
                jobs: loader::start(hwnd, WM_LOADED),
            })
        });
    }
    Ok(())
}

/// What is open now, if anything.
pub fn showing() -> Option<Kind> {
    with(|p| p.view.as_ref().filter(|_| p.open).map(View::kind)).flatten()
}

/// Open a panel above (or below) the point `anchor` on the bar.
pub fn show(view: View, anchor: i32, dpi: i32, on_top: bool) {
    let focus = view.takes_focus();
    let Some((hwnd, was_open)) = with(|p| {
        if p.dpi != dpi {
            p.dpi = dpi;
            p.canvas = None;
            p.icons.clear();
            for f in p.fonts {
                unsafe {
                    let _ = DeleteObject(f.into());
                }
            }
            let (ui, big) = (w!("Segoe UI Variable Text"), w!("Segoe UI Variable Display"));
            p.fonts = [
                make_font(ui, p.px(14), 400),
                make_font(ui, p.px(12), 400),
                make_font(big, p.px(18), 600),
                make_font(w!("Segoe Fluent Icons"), p.px(15), 400),
                make_font(big, p.px(42), 600),
                make_font(w!("Segoe Fluent Icons"), p.px(20), 400),
            ];
        }
        let was_open = std::mem::replace(&mut p.open, true);
        p.theme = Theme::read();
        p.theme.apply(p.hwnd, true);
        p.anchor = anchor;
        if !was_open {
            p.before = unsafe { GetForegroundWindow() };
        }
        p.on_top = on_top;
        p.view = Some(view); // the old one, with its live pictures, ends here
        p.hot = None;
        p.drag = None;
        p.glow.clear();
        p.levels.clear();
        p.lit.clear();
        p.seek = None;
        p.page = Spring::new(if was_open { 0.3 } else { 1.0 });
        (p.hwnd, was_open)
    }) else {
        return;
    };
    fit();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        if focus {
            crate::take_focus(hwnd);
        }
        if !was_open || !focus {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        SetTimer(Some(hwnd), TIMER_POLL, poll_every(), None);
        SetTimer(Some(hwnd), TIMER_AWAY, if focus { 60_000_000 } else { 120 }, None);
    }
}

/// A song's slider moves along; everything else changes rarely.
fn poll_every() -> u32 {
    if showing() == Some(Kind::Player) { 250 } else { 1000 }
}

/// Another song, or a change to this one. Closes the panel if there is none.
pub fn update_player(now: Option<Playing>) {
    if showing() != Some(Kind::Player) {
        return;
    }
    let Some(now) = now else { return close() };
    let resized = with(|p| {
        let before = p.wanted();
        if let Some(View::Player(old)) = &mut p.view {
            if old.title != now.title {
                p.page = Spring::new(0.3);
                p.seek = None;
            }
            *old = now;
        }
        p.redraw();
        before != p.wanted()
    });
    if resized == Some(true) {
        fit();
    }
}

pub fn update_quick(state: &State, cable: bool, battery: Option<(u8, bool)>) {
    let resized = with(|p| {
        let before = p.wanted();
        let held = p.drag == Some(1);
        let Some(View::Quick(q)) = &mut p.view else { return false };
        let brightness = q.state.brightness;
        q.state = state.clone();
        if held {
            q.state.brightness = brightness;
        }
        (q.cable, q.battery) = (cable, battery);
        p.redraw();
        before != p.wanted()
    });
    if resized == Some(true) {
        fit();
    }
}

/// Keep open sliders in step. Returns false if no panel shows the volume.
pub fn update_volume(volume: Option<(u32, bool)>) -> bool {
    with(|p| {
        let held = p.drag == Some(0);
        match &mut p.view {
            Some(View::Quick(q)) if p.open => q.volume = if held { q.volume } else { volume },
            Some(View::Mixer(m)) if p.open => {
                if let (Some((v, muted)), false) = (volume, held) {
                    (m.channels[0].level, m.channels[0].muted) = (v as f32 / 100.0, muted);
                }
            }
            _ => return false,
        }
        p.redraw();
        true
    }) == Some(true)
}

/// Size and place the window for what is in it.
fn fit() {
    let Some((hwnd, (w, h), anchor, on_top, gap)) = with(|p| (p.hwnd, p.wanted(), p.anchor, p.on_top, p.px(8))) else { return };
    unsafe {
        let b = crate::bar_place();
        let x = (anchor - w / 2).min(b.right - w).max(b.left);
        let y = if on_top { b.bottom + gap } else { b.top - gap - h };
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Live previews of an app's windows.
pub fn previews(key: &str, windows: &[HWND], anchor: i32, dpi: i32, on_top: bool) {
    let Some(hwnd) = with(|p| p.hwnd) else { return };
    let most = unsafe { GetSystemMetrics(SM_CXSCREEN) } * 96 / dpi.max(96) / CARD_W - 1;
    let cards = windows
        .iter()
        .take(most.clamp(1, 7) as usize)
        .map(|h| Card { window: *h, title: apps::title(*h), live: unsafe { DwmRegisterThumbnail(hwnd, *h).ok() } })
        .collect();
    show(View::Previews { key: key.into(), cards }, anchor, dpi, on_top);
}

/// Which app the open previews belong to.
pub fn previewing() -> Option<Key> {
    with(|p| match &p.view {
        Some(View::Previews { key, .. }) if p.open => Some(key.clone()),
        _ => None,
    })
    .flatten()
}

pub fn update_weather(w: &Weather) {
    with(|p| {
        if let (Some(View::Forecast(f)), true) = (&mut p.view, p.open) {
            *f = Some(Box::new(w.clone()));
        }
    });
    if showing() == Some(Kind::Forecast) {
        fit();
    }
}

pub fn close() {
    with(|p| {
        if std::mem::take(&mut p.open) {
            p.drag = None;
            p.redraw();
        }
    });
}

fn after_paint(hwnd: HWND, moving: bool) {
    if moving {
        return anim::next_frame(hwnd);
    }
    if with(|p| !p.open && p.shown.at == 0.0) == Some(true) {
        let before = with(|p| p.before).unwrap_or_default();
        unsafe {
            if GetForegroundWindow() == hwnd {
                let _ = SetForegroundWindow(before); // carry on where the user was
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = KillTimer(Some(hwnd), TIMER_POLL);
            let _ = KillTimer(Some(hwnd), TIMER_AWAY);
        }
        if with(|p| matches!(p.view, Some(View::Player(_)))) == Some(true) {
            crate::player(Cmd::Watch(false));
        }
        with(|p| {
            p.view = None;
            p.canvas = None;
            p.spots.clear();
            p.icons.clear();
        });
    }
}

/// Close previews once the mouse has left both them and the bar's button.
fn check_away() {
    thread_local!(static AWAY: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
    let Some(Some((hwnd, key))) = with(|p| match &p.view {
        Some(View::Previews { key, .. }) if p.open => Some((p.hwnd, key.clone())),
        _ => None,
    }) else {
        return;
    };
    let near = unsafe {
        let (mut m, mut r) = (POINT::default(), RECT::default());
        let _ = GetCursorPos(&mut m);
        let _ = GetWindowRect(hwnd, &mut r);
        // Allow for the gap between the panel and the bar.
        inside(&RECT { left: r.left, top: r.top - 12, right: r.right, bottom: r.bottom + 12 }, m.x, m.y)
    };
    if near || crate::hovered_app().is_some_and(|k| apps::same(&k, &key)) {
        AWAY.set(0);
    } else if AWAY.replace(AWAY.get() + 1) >= 2 {
        AWAY.set(0);
        close();
    }
}

/// Keep an open mixer true to what other programs do.
fn poll() {
    with(|p| {
        if matches!(&p.view, Some(View::Player(s)) if s.playing) {
            p.redraw(); // the song moved on
        }
    });
    let mixer = with(|p| p.open && p.drag.is_none() && matches!(p.view, Some(View::Mixer(_)))) == Some(true);
    if mixer {
        let Ok(new) = Mixer::load() else { return };
        let resized = with(|p| {
            let before = p.wanted();
            p.view = Some(View::Mixer(new));
            p.redraw();
            before != p.wanted()
        });
        if resized == Some(true) {
            fit();
        }
    }
    // Windows that were closed no longer need a card.
    let gone = with(|p| {
        let Some(View::Previews { cards, .. }) = &mut p.view else { return None };
        let before = cards.len();
        cards.retain(|c| unsafe { IsWindow(Some(c.window)).as_bool() });
        (cards.len() != before).then_some(cards.is_empty())
    });
    match gone.flatten() {
        Some(true) => close(),
        Some(false) => fit(),
        None => {}
    }
}

fn click(hwnd: HWND, act: Act) {
    match act {
        Act::Card(i) | Act::Close(i) => {
            let window = with(|p| match &p.view {
                Some(View::Previews { cards, .. }) => cards.get(i).map(|c| c.window),
                _ => None,
            });
            let Some(Some(window)) = window else { return };
            if act == Act::Card(i) {
                close();
                crate::activate(window);
            } else {
                unsafe {
                    let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                    SetTimer(Some(hwnd), TIMER_POLL, 150, None); // notice soon
                }
            }
        }
        Act::Mute(i) => drop(with(|p| {
            match &mut p.view {
                Some(View::Mixer(m)) => m.toggle_mute(i),
                Some(View::Quick(_)) => crate::toggle_mute(),
                _ => {}
            }
            p.redraw();
        })),
        Act::Output(i) => {
            with(|p| {
                if let Some(View::Mixer(m)) = &p.view {
                    m.choose_output(i);
                }
            });
            unsafe {
                SetTimer(Some(hwnd), TIMER_POLL, 200, None);
            }
        }
        Act::Month(n) => turn_month(Some(n)),
        Act::ThisMonth => turn_month(None),
        Act::Notifications => {
            close();
            crate::press_win_plus(VK_N);
        }
        Act::City => {
            close();
            crate::ask_city();
        }
        Act::Dismiss => close(),
        Act::Update => crate::update_now(),
        Act::OpenPlayer => {
            close();
            crate::open_player();
        }
        Act::Previous => crate::player(Cmd::Previous),
        Act::Toggle => crate::player(Cmd::Toggle),
        Act::Next => crate::player(Cmd::Next),
        Act::Shuffle | Act::Repeat => {
            let place = with(|p| match &p.view {
                Some(View::Player(s)) => s.place,
                _ => None,
            });
            let Some(Some(place)) = place else { return };
            match (act, place.shuffle, place.repeat) {
                (Act::Shuffle, Some(on), _) => crate::player(Cmd::Shuffle(!on)),
                (Act::Repeat, _, Some(r)) => crate::player(Cmd::Repeat(match r {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                })),
                _ => {}
            }
        }
        Act::Settings => {
            close();
            quick::open_settings("");
        }
        Act::Tile(Tile::Shot) => {
            close();
            crate::screenshot();
        }
        Act::Tile(Tile::More) => {
            close();
            crate::press_win_plus(VK_A); // Windows' own
        }
        Act::Tile(tile) | Act::Page(tile) => {
            let page = match tile {
                Tile::Bluetooth => "bluetooth",
                Tile::Night => "nightlight",
                Tile::Dark => "personalization-colors",
                Tile::Mic => "privacy-microphone",
                Tile::Awake => "powersleep",
                _ => "network-status",
            };
            // Show the switch moving at once; the real state follows.
            let command = with(|p| {
                let Some(View::Quick(q)) = &mut p.view else { return None };
                let (state, make): (_, fn(bool) -> quick::Cmd) = match tile {
                    Tile::Bluetooth => (&mut q.state.bluetooth, quick::Cmd::Bluetooth),
                    Tile::Night => (&mut q.state.night, quick::Cmd::Night),
                    Tile::Dark => (&mut q.state.dark, quick::Cmd::Dark),
                    Tile::Mic => (&mut q.state.mic, quick::Cmd::Mic),
                    Tile::Awake => (&mut q.state.awake, quick::Cmd::Awake),
                    _ => (&mut q.state.wifi, quick::Cmd::Wifi),
                };
                let on = !(*state).filter(|_| matches!(act, Act::Tile(_)))?;
                *state = Some(on);
                p.redraw();
                Some(make(on))
            });
            match command {
                Some(Some(c)) => quick::send(c),
                _ => {
                    close();
                    quick::open_settings(page);
                }
            }
        }
        Act::Slider(_) => {}
    }
}

/// Go `n` months along, or back to today.
fn turn_month(n: Option<i32>) {
    with(|p| {
        if let Some(View::Calendar(y, m)) = &mut p.view {
            let to = n.map_or_else(|| (dates::today().0, dates::today().1), |n| dates::shift_month((*y, *m), n));
            if to != (*y, *m) && (1900..2200).contains(&to.0) {
                (*y, *m) = to;
                p.page = Spring::new(0.2);
                p.redraw();
            }
        }
    });
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let moving = with(|p| p.paint(dc));
            let _ = EndPaint(hwnd, &ps);
            after_paint(hwnd, moving == Some(true));
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        // Clicked somewhere else
        WM_ACTIVATE if wp.0 & 0xffff == 0 => {
            if with(|p| p.view.as_ref().is_some_and(View::takes_focus)) == Some(true) {
                close();
            }
        }
        WM_CLOSE => close(),
        WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
            VK_ESCAPE => close(),
            VK_SPACE if showing() == Some(Kind::Player) => crate::player(Cmd::Toggle),
            VK_LEFT | VK_PRIOR => turn_month(Some(-1)),
            VK_RIGHT | VK_NEXT => turn_month(Some(1)),
            VK_HOME => turn_month(None),
            _ => {}
        },
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut t);
            with(|p| {
                if let Some(i) = p.drag.filter(|_| wp.0 & MK_LBUTTON.0 as usize != 0) {
                    return p.drag_to(i, x);
                }
                let now = p.act_at(x, y);
                if now != p.hot {
                    p.hot = now;
                    p.redraw();
                }
            });
        }
        WM_MOUSELEAVE => drop(with(|p| {
            p.hot = None;
            p.redraw();
        })),
        WM_LBUTTONDOWN => {
            let slider = with(|p| match p.act_at(x, y) {
                Some(Act::Slider(i)) => {
                    p.drag = Some(i);
                    p.drag_to(i, x);
                    true
                }
                _ => false,
            });
            if slider == Some(true) {
                SetCapture(hwnd);
            }
        }
        WM_LBUTTONUP => {
            // Let go of the song's slider: jump there.
            let to = with(|p| {
                let to = p.seek.take()? as f64;
                let Some(View::Player(Playing { place: Some(place), .. })) = &mut p.view else { return None };
                let seconds = to * place.length;
                place.jump(seconds);
                p.redraw();
                Some(seconds)
            });
            if let Some(Some(to)) = to {
                crate::player(Cmd::Seek(to));
            }
            let act = with(|p| if p.drag.take().is_some() { None } else { p.act_at(x, y).filter(|_| p.open) });
            let _ = ReleaseCapture();
            if let Some(Some(act)) = act {
                click(hwnd, act);
            }
        }
        WM_MBUTTONUP => {
            if let Some(Some(Act::Card(i))) = with(|p| p.act_at(x, y)) {
                click(hwnd, Act::Close(i));
            }
        }
        WM_MOUSEWHEEL => {
            let up = (wp.0 >> 16) as i16 > 0;
            let calendar = with(|p| {
                if let (Some(Act::Slider(i) | Act::Mute(i)), Some(View::Mixer(m))) = (p.hot, &mut p.view) {
                    let level = m.channels.get(i).map_or(0.0, |c| c.level);
                    m.set_level(i, level + if up { 0.02 } else { -0.02 });
                    p.redraw();
                } else if let (Some(Act::Slider(i)), Some(View::Quick(q))) = (p.hot, &p.view) {
                    let level = if i == 0 { q.volume.map_or(0.0, |v| v.0 as f32 / 100.0) } else { q.state.brightness.unwrap_or(0.0) };
                    p.set_level(i, level + if up { 0.02 } else { -0.02 });
                    p.redraw();
                }
                matches!(p.view, Some(View::Calendar(..)))
            });
            if calendar == Some(true) {
                turn_month(Some(if up { -1 } else { 1 }));
            }
        }
        WM_TIMER if wp.0 == TIMER_AWAY => check_away(),
        WM_TIMER if wp.0 == TIMER_POLL => {
            SetTimer(Some(hwnd), TIMER_POLL, poll_every(), None);
            poll();
        }
        WM_LOADED => {
            if let Done::App { key, name, icon } = *Box::from_raw(lp.0 as *mut Done) {
                with(|p| {
                    p.waiting.remove(&key);
                    p.icons.insert(key, (name, icon));
                    p.redraw();
                });
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

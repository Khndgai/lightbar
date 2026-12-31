//! The settings page in the start menu, and the list for adding apps to the bar.
//! What can be switched is identified by the same numbers as in the bar's own
//! right-click menu (see `command` in main.rs).
use super::*;
use crate::{canvas::lerp, clipboard, install, theme, update, winkey};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Slider {
    Icon,
    Height,
    Tile,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Act {
    Do(usize),
    Slide(Slider),
    City,
    Name,
    AddApps,
    Remove(usize),
}

enum Control {
    Switch(usize, bool),
    /// Which one, now, smallest, largest.
    Slide(Slider, i32, (i32, i32)),
    Pick(Vec<(usize, &'static str, bool)>),
    Colors(usize),
    Link(Act, String),
}

struct Line {
    r: RECT,
    title: &'static str,
    note: String,
    control: Control,
    /// Where the control itself is drawn.
    at: RECT,
}

#[derive(Default)]
pub struct Sheet {
    lines: Vec<Line>,
    cards: Vec<RECT>,
    pub pins: Vec<(Key, String)>,
    knobs: HashMap<usize, Spring>,
    /// The highlight behind the chosen option: left and width.
    marks: HashMap<usize, [Spring; 2]>,
    pub sliding: Option<Slider>,
}

const LINE: i32 = 50;
const PIN: i32 = 44;
const ACROSS: i32 = 3;
const SWATCH: i32 = 26;

impl Menu {
    pub fn settings_view(&self) -> usize {
        self.cats().len() + 2
    }

    pub fn on_settings(&self) -> bool {
        self.view == self.settings_view() && !self.searching()
    }

    /// Choosing apps for the bar. The search box stays on this page.
    pub fn on_adding(&self) -> bool {
        self.view == self.settings_view() + 1 && self.prompt.is_none()
    }

    /// Look at the settings again after something changed.
    pub fn reread(&mut self) {
        if let Some(s) = crate::settings() {
            if s.tile != self.set.tile {
                self.icons.clear();
            }
            self.on_top = s.top;
            self.set = s;
        }
        self.sheet.pins = crate::pins();
        self.theme = Theme::read();
        self.theme.apply(self.hwnd, true);
        self.page.rest();
        self.set_song(crate::song());
        self.arrange();
    }

    fn section(&mut self, title: &str, y: &mut i32, lines: Vec<(&'static str, String, Control)>) {
        let (x0, inner) = self.columns();
        self.headings.push((title.into(), 0, *y));
        *y += self.px(34);
        let top = *y;
        for (title, note, control) in lines {
            let r = rect(x0, *y, inner, self.px(LINE));
            let end = r.right - self.px(18);
            let mid = |w: i32, h: i32| rect(end - w, r.top + (r.bottom - r.top - h) / 2, w, h);
            let at = match &control {
                Control::Switch(id, _) => {
                    self.page.spots.push((Spot::Set(Act::Do(*id)), r));
                    mid(self.px(42), self.px(24))
                }
                Control::Slide(s, ..) => {
                    let at = mid(self.px(236), self.px(LINE));
                    let grab = self.px(12);
                    self.page.spots.push((Spot::Set(Act::Slide(*s)), rect(at.left - grab, at.top, at.right - at.left - self.px(36) + grab * 2, at.bottom - at.top)));
                    RECT { right: at.right - self.px(36), ..at }
                }
                Control::Pick(options) => {
                    let w = self.px(92);
                    let at = mid(w * options.len() as i32, self.px(30));
                    for (i, o) in options.iter().enumerate() {
                        self.page.spots.push((Spot::Set(Act::Do(o.0)), rect(at.left + w * i as i32, at.top, w, at.bottom - at.top)));
                    }
                    at
                }
                Control::Colors(_) => {
                    let (s, step) = (self.px(SWATCH), self.px(SWATCH + 10));
                    let n = theme::PALETTES.len() as i32;
                    let at = mid(step * n - (step - s), s);
                    for i in 0..n {
                        self.page.spots.push((Spot::Set(Act::Do(20 + i as usize)), rect(at.left + step * i, at.top, s, s)));
                    }
                    at
                }
                Control::Link(act, _) => {
                    self.page.spots.push((Spot::Set(*act), r));
                    mid(self.px(260), self.px(LINE))
                }
            };
            self.sheet.lines.push(Line { r, title, note, control, at });
            *y += self.px(LINE);
        }
        self.sheet.cards.push(rect(x0, top, inner, *y - top));
        *y += self.px(14);
    }

    pub fn arrange_settings(&mut self, y: &mut i32) {
        self.sheet.lines.clear();
        self.sheet.cards.clear();
        let s = self.set.clone();
        let on = |b: &std::sync::atomic::AtomicBool| b.load(Ordering::Relaxed);
        let none = String::new;
        let switch = |title, note: &str, id, on| (title, note.to_string(), Control::Switch(id, on));
        self.section("Taskbar", y, vec![
            ("Icon size", none(), Control::Slide(Slider::Icon, s.icon, apps::ICON)),
            ("Bar height", none(), Control::Slide(Slider::Height, s.height, apps::HEIGHT)),
            switch("Hide when not in use", "Slides away. Touch the edge of the screen to bring it back", 40, s.auto_hide),
            ("Position", none(), Control::Pick(vec![(1, "Bottom", !s.top), (1, "Top", s.top)])),
            ("Apps", none(), Control::Pick(vec![(43, "Center", !s.left), (43, "Left", s.left)])),
            switch("Weather", "", 4, s.weather),
            ("Weather city", none(), Control::Link(Act::City, s.city.clone())),
            switch("CPU and RAM", "", 6, s.stats),
            switch("Music", "", 7, s.music),
            switch("Window previews", "", 32, s.previews),
        ]);

        self.headings.push(("Apps on the taskbar".into(), 0, *y));
        *y += self.px(34);
        let (x0, inner) = self.columns();
        let (pad, h, top) = (self.px(6), self.px(PIN), *y);
        let w = (inner - pad * 2) / ACROSS;
        let n = self.sheet.pins.len();
        for i in 0..n + 1 {
            let cell = rect(x0 + pad + i as i32 % ACROSS * w, top + pad + i as i32 / ACROSS * h, w, h);
            if i < n {
                self.page.spots.push((Spot::Set(Act::Remove(i)), rect(cell.right - self.px(36), cell.top + self.px(8), self.px(28), self.px(28))));
            } else {
                self.page.spots.push((Spot::Set(Act::AddApps), cell));
            }
        }
        let tall = (n as i32 / ACROSS + 1) * h + pad * 2;
        self.sheet.cards.push(rect(x0, top, inner, tall));
        *y += tall + self.px(14);

        self.section("Start menu", y, vec![
            ("Icon size", none(), Control::Slide(Slider::Tile, s.tile, apps::TILE)),
            ("Your name", none(), Control::Link(Act::Name, self.name())),
            switch("Windows key", "Opens this menu instead of Windows' own", 34, on(&winkey::ON)),
            switch("Clipboard history", "", 33, on(&clipboard::ON)),
        ]);
        let glass = theme::STYLE.load(Ordering::Relaxed);
        let blur = if theme::windows_blur_on() { "" } else { "Blur needs transparency effects turned on in Windows" };
        let colors = s.palette as usize % theme::PALETTES.len();
        self.section("Looks", y, vec![
            ("Glass", blur.into(), Control::Pick(vec![(10, "Blurred", glass == theme::BLURRED), (11, "Clear", glass == theme::CLEAR), (12, "Solid", glass == theme::SOLID)])),
            ("Colors", theme::PALETTES[colors].0.into(), Control::Colors(colors)),
            switch("Animations", "", 8, on(&anim::ON)),
            switch("Volume and brightness popup", "", 35, s.levels),
        ]);
        let mut more = vec![
            switch("Replace the Windows taskbar", "It comes back whenever LightBar closes", 30, s.replace),
            switch("Start with Windows", "", 9, install::starts_with_windows()),
        ];
        if update::DOWNLOADED {
            more.push(switch("Check for updates", "", 37, on(&update::ON)));
        }
        self.section(concat!("LightBar ", env!("CARGO_PKG_VERSION")), y, more);
    }

    /// Every app, with those already on the bar marked.
    pub fn arrange_adding(&mut self, q: &str, y: &mut i32) {
        let mut found: Vec<(u8, usize)> = (0..self.apps.len())
            .filter_map(|i| if q.is_empty() { Some((0, i)) } else { categories::rank(&self.apps[i].name, q).map(|r| (r, i)) })
            .collect();
        found.sort();
        let mut lines: Vec<(Key, String)> = vec![];
        if q.is_empty() {
            lines.extend([("back:".to_string(), "Back to settings".to_string()), ("pick:".into(), "Choose a file, folder or program...".into())]);
        }
        let from = lines.len();
        lines.extend(found.iter().map(|(_, i)| (self.apps[*i].key.clone(), self.apps[*i].name.clone())));
        self.add_lines(lines, y);
        for (n, (_, i)) in found.iter().enumerate() {
            let pin = &self.apps[*i].pin;
            if self.sheet.pins.iter().any(|p| pin.covers(&p.0)) {
                self.rows[from + n].note = "On the taskbar".into();
            }
        }
    }

    pub fn advance_settings(&mut self) {
        let f = &mut self.motion.frames;
        let s = &mut self.sheet;
        for l in &s.lines {
            match &l.control {
                Control::Switch(id, on) => {
                    f.fade(s.knobs.entry(*id).or_insert(Spring::new(*on as u8 as f32)), *on, anim::NORMAL);
                }
                Control::Pick(options) => {
                    let w = (l.at.right - l.at.left) / options.len() as i32;
                    let i = options.iter().position(|o| o.2).unwrap_or(0) as i32;
                    let to = [(l.at.left + w * i) as f32, w as f32];
                    let m = s.marks.entry(options[0].0).or_insert(to.map(Spring::new));
                    for (v, to) in m.iter_mut().zip(to) {
                        f.ease(v, to, anim::NORMAL, 0.05);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn paint_settings(&mut self, c: &mut Canvas) {
        let t = self.theme;
        let [text, small, _, glyph, bold] = self.fonts;
        let glow = |a: Act| self.page.glow.get(&Spot::Set(a)).map_or(0.0, |g| g.at);
        // Readable on any wallpaper colour.
        let wash = (lerp(t.wash[0], 0xFFFFFF, 0.12), lerp(t.wash[2], 0xFFFFFF, 0.12));
        for card in &self.sheet.cards {
            c.round(*card, self.px(14) as f32, t.fg, 0.06);
        }
        for l in &self.sheet.lines {
            let (r, at) = (l.r, l.at);
            let (h, tall) = (r.bottom - r.top, at.bottom - at.top);
            let inside = rect(r.left + self.px(5), r.top + self.px(3), r.right - r.left - self.px(10), h - self.px(6));
            let hover = match &l.control {
                Control::Switch(id, _) => glow(Act::Do(*id)),
                Control::Link(a, _) => glow(*a),
                _ => 0.0,
            };
            c.round(inside, self.px(10) as f32, t.fg, 0.07 * hover);
            let (x, room) = (r.left + self.px(18), at.left - self.px(30) - r.left);
            if l.note.is_empty() {
                c.text(text, l.title, rect(x, r.top, room, h), t.fg, DT_LEFT);
            } else {
                c.text(text, l.title, rect(x, r.top + self.px(6), room, self.px(20)), t.fg, DT_LEFT);
                c.text(small, &l.note, rect(x, r.top + self.px(26), room, self.px(17)), t.dim, DT_LEFT);
            }
            match &l.control {
                Control::Switch(id, on) => {
                    let k = self.sheet.knobs.get(id).map_or(*on as u8 as f32, |s| s.at);
                    let round = tall as f32 / 2.0;
                    c.round(at, round, t.fg, 0.18 * (1.0 - k));
                    c.fade(at, round, wash, 0.95 * k);
                    let (gap, size) = (self.px(4) as f32, (tall - self.px(8)) as f32);
                    let left = at.left as f32 + gap + ((at.right - at.left) as f32 - gap * 2.0 - size) * k;
                    let top = at.top as f32 + gap;
                    c.fade_at([left, top, left + size, top + size], size / 2.0, (0xFFFFFF, 0xFFFFFF), 0.95);
                }
                Control::Slide(which, v, (least, most)) => {
                    let hot = glow(Act::Slide(*which)).max((self.sheet.sliding == Some(*which)) as u8 as f32);
                    let k = (*v - least) as f32 / (most - least) as f32;
                    let mid = (at.top + at.bottom) as f32 / 2.0;
                    let thin = self.px(4) as f32 / 2.0;
                    let x = at.left as f32 + (at.right - at.left) as f32 * k;
                    c.fade_at([at.left as f32, mid - thin, at.right as f32, mid + thin], thin, (t.fg, t.fg), 0.18);
                    c.fade_at([at.left as f32, mid - thin, x, mid + thin], thin, wash, 1.0);
                    let knob = self.px(8) as f32 + self.px(2) as f32 * hot;
                    c.fade_at([x - knob, mid - knob, x + knob, mid + knob], knob, (0xFFFFFF, 0xFFFFFF), 1.0);
                    c.text(text, &v.to_string(), rect(at.right + self.px(8), at.top, self.px(28), tall), t.dim, DT_RIGHT);
                }
                Control::Pick(options) => {
                    let round = self.px(9) as f32;
                    c.round(at, round, t.fg, 0.08);
                    let w = (at.right - at.left) / options.len() as i32;
                    if let Some([x, w]) = self.sheet.marks.get(&options[0].0) {
                        c.fade_at([x.at, at.top as f32, x.at + w.at, at.bottom as f32], round, wash, 0.75);
                    }
                    for (i, (_, label, on)) in options.iter().enumerate() {
                        c.text(text, label, rect(at.left + w * i as i32, at.top, w, tall), if *on { 0xFFFFFF } else { t.fg }, DT_CENTER);
                    }
                }
                Control::Colors(chosen) => {
                    for (i, (name, mut colors)) in theme::PALETTES.iter().enumerate() {
                        if i == theme::WALLPAPER as usize {
                            colors = [0, 1, 2].map(|k| theme::FROM_WALLPAPER[k].load(Ordering::Relaxed));
                        } else if *name == "None" {
                            colors = [0x8E8E98; 3];
                        }
                        let grow = self.px(2) as f32 * glow(Act::Do(20 + i));
                        let x = (at.left + self.px(SWATCH + 10) * i as i32) as f32;
                        let (y, s) = (at.top as f32, tall as f32);
                        c.fade_at([x - grow, y - grow, x + s + grow, y + s + grow], s / 2.0 + grow, (colors[0], colors[2]), 1.0);
                        if i == *chosen {
                            c.text(bold, "\u{2713}", rect(x as i32, at.top, tall, tall), 0xFFFFFF, DT_CENTER);
                        }
                    }
                }
                Control::Link(_, value) => {
                    let arrow = rect(at.right - self.px(14), at.top, self.px(16), tall);
                    c.text(glyph, "\u{E76C}", arrow, t.dim, DT_CENTER);
                    c.text(text, value, rect(at.left, at.top, arrow.left - self.px(10) - at.left, tall), t.dim, DT_RIGHT);
                }
            }
        }

        // The apps, each with a cross to take it off.
        let size = self.icon_size(Kind::Line);
        for (spot, r) in &self.page.spots {
            match spot {
                Spot::Set(Act::Remove(i)) => {
                    let Some((key, name)) = self.sheet.pins.get(*i) else { continue };
                    let cell = rect(r.right + self.px(8) - (self.columns().1 - self.px(12)) / ACROSS, r.top - self.px(8), 0, self.px(PIN));
                    let icon = rect(cell.left + self.px(12), cell.top, size, self.px(PIN));
                    match self.icons.get(&(key.clone(), size)) {
                        Some(Some(i)) => c.icon(i, rect(icon.left, icon.top + (self.px(PIN) - i.h) / 2, i.w, i.h)),
                        Some(None) => {}
                        None => self.wanted.borrow_mut().push((key.clone(), size)),
                    }
                    let x = icon.right + self.px(12);
                    c.text(text, name, rect(x, cell.top, r.left - self.px(4) - x, self.px(PIN)), t.fg, DT_LEFT);
                    let on = glow(Act::Remove(*i));
                    c.round(*r, self.px(8) as f32, t.fg, 0.12 * on);
                    c.text(small, "\u{2715}", *r, lerp(t.dim, t.fg, on), DT_CENTER);
                }
                Spot::Set(Act::AddApps) => {
                    let cell = rect(r.left + self.px(2), r.top + self.px(2), r.right - r.left - self.px(4), r.bottom - r.top - self.px(4));
                    c.round(cell, self.px(10) as f32, t.fg, 0.08 * glow(Act::AddApps));
                    let mark = rect(r.left + self.px(12), r.top + (r.bottom - r.top - size) / 2, size, size);
                    c.fade(mark, self.px(8) as f32, wash, 0.95);
                    c.text(glyph, "\u{E710}", mark, 0xFFFFFF, DT_CENTER);
                    let x = mark.right + self.px(12);
                    c.text(text, "Add apps", rect(x, r.top, r.right - x, r.bottom - r.top), t.fg, DT_LEFT);
                }
                _ => {}
            }
        }
    }

    /// The value under the mouse, if it is a new one.
    fn slide_to(&mut self, which: Slider, x: i32) -> Option<i32> {
        let l = self.sheet.lines.iter_mut().find(|l| matches!(l.control, Control::Slide(s, ..) if s == which))?;
        let Control::Slide(_, v, (least, most)) = &mut l.control else { return None };
        let k = (x - l.at.left) as f32 / (l.at.right - l.at.left).max(1) as f32;
        let new = *least + (k.clamp(0.0, 1.0) * (*most - *least) as f32).round() as i32;
        let changed = std::mem::replace(v, new) != new;
        self.redraw();
        changed.then_some(new)
    }

    /// The bar keeps its icons smaller than itself, so one slider can push the other.
    fn show_sizes(&mut self) {
        let Some(s) = crate::settings() else { return };
        for l in &mut self.sheet.lines {
            match &mut l.control {
                Control::Slide(Slider::Icon, v, _) => *v = s.icon,
                Control::Slide(Slider::Height, v, _) => *v = s.height,
                _ => {}
            }
        }
        self.redraw();
    }
}

/// The mouse went down here. True if it took hold of a slider.
pub fn grab(x: i32, y: i32) -> bool {
    let on = with(|m| {
        let which = match m.spot_at(x, y) {
            Some(Spot::Set(Act::Slide(s))) => s,
            _ => return false,
        };
        m.sheet.sliding = Some(which);
        true
    });
    on == Some(true) && drag(x)
}

/// Follow the mouse. False if no slider is being held.
pub fn drag(x: i32) -> bool {
    let Some(Some((which, new))) = with(|m| m.sheet.sliding.map(|s| (s, m.slide_to(s, x)))) else { return false };
    if let Some(v) = new {
        match which {
            Slider::Icon => crate::set_sizes(Some(v), None, false),
            Slider::Height => crate::set_sizes(None, Some(v), false),
            Slider::Tile => {}
        }
        with(|m| m.show_sizes());
    }
    true
}

/// The mouse let go: now other windows may make room.
pub fn let_go() {
    let held = with(|m| {
        let s = m.sheet.sliding.take()?;
        m.sheet.lines.iter().find_map(|l| match l.control {
            Control::Slide(which, v, _) if which == s => Some((s, v)),
            _ => None,
        })
    });
    let Some(Some((which, v))) = held else { return };
    match which {
        Slider::Tile => crate::set_tile(v),
        _ => crate::set_sizes(None, None, true),
    }
    with(|m| m.reread());
    place();
}

pub fn click(hwnd: HWND, act: Act) {
    match act {
        Act::Do(id @ (1 | 43)) => {
            // Both options have the same number: go to the other side
            // only when that one was clicked.
            let other = with(|m| {
                let l = m.sheet.lines.iter().find(|l| matches!(&l.control, Control::Pick(o) if o[0].0 == id))?;
                let right = m.mouse.0 >= (l.at.left + l.at.right) / 2;
                Some(right != if id == 1 { m.set.top } else { m.set.left })
            });
            if other.flatten() == Some(true) {
                crate::command(id);
                with(|m| m.reread());
                place();
            }
        }
        Act::Do(id) => {
            crate::command(id);
            with(|m| m.reread());
            crate::take_focus(hwnd); // changing the taskbar can take it away
        }
        Act::Slide(_) => {}
        Act::City => start_prompt(Prompt::City),
        Act::Name => start_prompt(Prompt::Name),
        Act::AddApps => drop(with(|m| m.show_view(m.settings_view() + 1))),
        Act::Remove(i) => {
            if let Some(Some((key, _))) = with(|m| m.sheet.pins.get(i).cloned()) {
                crate::set_pinned(&apps::as_pin(&key), false);
                with(|m| m.reread());
            }
        }
    }
}

/// A line in the list of apps to add was chosen.
pub fn choose(hwnd: HWND, key: &str) {
    match key {
        "back:" => drop(with(|m| m.show_view(m.settings_view()))),
        "pick:" => pick(hwnd),
        _ => {
            switch_pin(key);
            with(|m| {
                let (at, chosen) = (m.scroll, m.selected);
                m.sheet.pins = crate::pins();
                m.arrange();
                m.scroll_to(at);
                m.selected = chosen;
            });
        }
    }
}

/// Is this app or file on the bar?
pub fn is_pinned(key: &str) -> bool {
    let pin = apps::as_pin(key);
    crate::pins().iter().any(|p| pin.covers(&p.0))
}

pub fn switch_pin(key: &str) {
    crate::set_pinned(&apps::as_pin(key), !is_pinned(key));
}

fn pick(hwnd: HWND) {
    let choice = menu::run(hwnd, &[(1, "File or program...".to_string()), (2, "Folder...".into())]);
    if choice == 0 {
        return;
    }
    close();
    if let Some(p) = apps::pick(choice == 2) {
        crate::set_pinned(&apps::as_pin(&p), true);
    }
    open(true);
}

/// Open the menu on the settings page, or on the list of apps to add.
pub fn open(adding: bool) {
    if !is_open() {
        crate::open_menu();
    }
    with(|m| m.show_view(m.settings_view() + adding as usize));
}

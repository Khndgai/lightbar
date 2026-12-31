//! The start menu: categories down the side, search, apps, files, power.
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::Path,
    sync::mpsc::Sender,
    time::Instant,
};

use windows::{
    core::{w, HSTRING, PWSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        Security::Authentication::Identity::{GetUserNameExW, NameDisplay},
        System::{Com::*, Power::SetSuspendState, Shutdown::LockWorkStation, SystemServices::MK_LBUTTON},
        UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
};

use crate::{
    anim::{self, Frames, Spring},
    apps::{self, Icon, Key, Pin},
    canvas::{inside, make_font, rect, Backdrop, Canvas},
    categories::{self, Category, Entry},
    clipboard, find,
    loader::{self, Done, Job},
    menu,
    theme::Theme,
    tick, timers,
};

#[path = "start_page.rs"]
mod page;
#[path = "start_settings.rs"]
mod prefs;
pub use prefs::open as open_settings;
pub use page::update_song;
use page::{Page, Spot};

const WM_APPS_READY: u32 = WM_APP + 10;
const WM_LOADED: u32 = WM_APP + 11;
const WM_FOUND: u32 = WM_APP + 12;
const WIDTH: i32 = 840;
const HEIGHT: i32 = 760;
const SIDEBAR: i32 = 190;
const COLUMNS: i32 = 5;
const CLIPS: (u32, u32) = (0x2FC6D6, 0x1B86C4);
const ALL_APPS: (u32, u32) = (0x8A94A6, 0x5E6778);
const SETTINGS: (u32, u32) = (0x9A7BFF, 0x6A5AE0);

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Tile,
    Line,
    Add,
}

struct Row {
    key: Key,
    name: String,
    r: RECT, // before scrolling
    kind: Kind,
    note: String, // small, at the end of a line
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Me,
    View(usize),
    New,
    Power,
}

/// The search box doubles as the place to type a name.
#[derive(Clone, Copy, PartialEq)]
enum Prompt {
    City,
    NewCategory,
    Rename(usize),
    Name,
    /// A new note, or a change to one. Typed on the page itself.
    Note(Option<usize>),
}

/// What is moving in the menu.
struct Motion {
    frames: Frames,
    shown: Spring,      // the whole menu, 0 = closed
    page: Spring,       // the category's contents, sliding in after a switch
    scroll: Spring,     // follows Menu::scroll
    card: [Spring; 4],  // highlight: left, top, right, bottom
    card_on: Spring,
    tab: Spring,        // highlight in the sidebar
    tab_on: Spring,
    hover: Vec<Spring>, // each sidebar entry
    tiles: HashMap<Key, [Spring; 2]>, // where each tile is, while rearranging
    lift: HashMap<Key, Spring>, // the tile under the mouse
}

/// A tile being dragged. Positions are in the window.
struct Drag {
    key: Key,
    start: (i32, i32),
    grab: (i32, i32),
    at: (i32, i32),
    moving: bool,
}

struct Menu {
    hwnd: HWND,
    bar: HWND,
    dpi: i32,
    on_top: bool,
    theme: Theme,
    fonts: [HFONT; 5], // text, small, heading, glyphs, bold
    canvas: Option<Canvas>,
    backdrop: Option<Backdrop>, // kept while closed, so opening is instant
    apps: Vec<Entry>,
    scanned: Option<Instant>,
    categories: Option<Vec<Category>>,
    folders: Vec<Key>,
    recent: Vec<(Key, u64)>, // and how many seconds ago
    page: Page,
    colors: HashMap<Key, Option<u32>>, // each icon's own, for its glow
    view: usize, // a category, then "All apps", then the clipboard
    prompt: Option<Prompt>,
    icons: HashMap<(Key, i32), Option<Icon>>,
    query: String,
    rows: Vec<Row>,
    headings: Vec<(String, i32, i32)>,
    content: i32,
    scroll: i32,
    selected: Option<usize>,
    mouse: (i32, i32),
    user: String,
    open: bool,
    by_wheel: bool,   // the last scroll came from the mouse
    motion: Motion,
    jobs: Sender<Job>,
    waiting: HashSet<(Key, i32)>,
    drag: Option<Drag>,
    before: HWND, // the window that was in front when the menu opened
    set: apps::Settings,
    sheet: prefs::Sheet,
    wanted: RefCell<Vec<(Key, i32)>>, // icons a page needs
    finder: Sender<String>,
    files: (String, Vec<Key>), // found for what was typed
}

thread_local!(static MENU: RefCell<Option<Menu>> = const { RefCell::new(None) });

fn with<R>(f: impl FnOnce(&mut Menu) -> R) -> Option<R> {
    MENU.with(|m| m.try_borrow_mut().ok()?.as_mut().map(f))
}

fn is_app(key: &str) -> bool {
    key.starts_with("app:")
}

fn clip_line((id, text): (u32, String)) -> (Key, String) {
    (format!("clip:{id}"), text)
}

/// Lines that aren't apps or files have a symbol instead of an icon.
fn symbol(key: &str) -> Option<&'static str> {
    if key.starts_with("clip:") {
        Some("\u{E77F}")
    } else if key.starts_with("note:") {
        Some("\u{E70B}")
    } else if key == "back:" {
        Some("\u{E72B}")
    } else if key == "pick:" {
        Some("\u{E8E5}")
    } else if key.starts_with("calc:") {
        Some("\u{E8EF}")
    } else if key.starts_with("page:") {
        Some("\u{E713}")
    } else if key.starts_with("web:") {
        Some("\u{E774}")
    } else if key.starts_with("run:") {
        Some("\u{E756}")
    } else if key.starts_with("cmd:") {
        Some("\u{E7E8}")
    } else {
        key.starts_with("timer:").then_some("\u{E916}")
    }
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map_or(path.to_string(), |n| n.to_string_lossy().into_owned())
}

impl Menu {
    fn px(&self, v: i32) -> i32 {
        (v * self.dpi + 48) / 96
    }

    fn size(&self) -> (i32, i32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        (r.right, r.bottom)
    }

    /// Top and bottom of the scrolling area.
    fn body(&self) -> (i32, i32) {
        (self.px(if self.on_home() { 72 } else { 116 }), self.size().1 - self.px(12))
    }

    /// Is the page replaced by results, or by a name being typed?
    fn searching(&self) -> bool {
        match self.prompt {
            Some(Prompt::Note(_)) => false,
            Some(_) => true,
            None => !self.query.is_empty(),
        }
    }

    fn cats(&self) -> &[Category] {
        self.categories.as_deref().unwrap_or_default()
    }

    /// Everything clickable down the left side.
    fn sidebar(&self) -> Vec<(Side, RECT)> {
        let (x, w, h) = (self.px(12), self.px(SIDEBAR - 24), self.px(38));
        let mut y = self.px(20);
        let mut out = Vec::new();
        let extra = 1 + clipboard::ON.load(std::sync::atomic::Ordering::Relaxed) as usize;
        for i in 0..self.cats().len() + extra {
            out.push((Side::View(i), rect(x, y, w, h)));
            y += h + self.px(4);
        }
        let low = self.size().1 - self.px(50) - h - self.px(4);
        out.push((Side::View(self.settings_view()), rect(x, low.max(y), w, h)));
        if self.cats().len() < categories::MOST {
            out.push((Side::New, rect(x, y, w, h)));
        }
        let s = self.px(34);
        out.push((Side::Me, rect(x, self.size().1 - self.px(50), w - s - self.px(4), self.px(38))));
        out.push((Side::Power, rect(x + w - s, self.size().1 - self.px(14) - s, s, s)));
        out
    }

    fn side_at(&self, x: i32, y: i32) -> Option<Side> {
        self.sidebar().into_iter().rev().find(|(_, r)| inside(r, x, y)).map(|s| s.0)
    }

    fn redraw(&self) {
        self.page.stale.set(true);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Start at the new place instead of travelling there, and slide it in.
    fn jump(&mut self) {
        self.motion.scroll = Spring::new(self.scroll as f32);
        self.motion.card_on = Spring::default();
        self.motion.page = Spring::default();
        self.motion.tiles.clear();
    }

    fn on_clips(&self) -> bool {
        self.view == self.cats().len() + 1
    }

    /// May this tile be moved? (The fixed folders on the Files page may not.)
    fn can_drag(&self, key: &str) -> bool {
        self.query.is_empty() && self.prompt.is_none() && self.cats().get(self.view).is_some_and(|c| c.items.iter().any(|k| k == key))
    }

    /// Move the dragged tile to where the mouse is.
    fn drag_to(&mut self, x: i32, y: i32) {
        let far = self.px(6);
        let Some(d) = &mut self.drag else { return };
        d.at = (x, y);
        d.moving |= (x - d.start.0).abs().max((y - d.start.1).abs()) > far;
        if !d.moving {
            return;
        }
        let key = d.key.clone();
        let over = self.row_at(x, y).and_then(|i| self.rows.get(i)).filter(|r| r.kind == Kind::Tile).map(|r| r.key.clone());
        if let Some(over) = over.filter(|o| *o != key && self.can_drag(o)) {
            let view = self.view;
            if let Some(c) = self.categories.as_mut().and_then(|c| c.get_mut(view)) {
                let at = |k: &str| c.items.iter().position(|i| i == k);
                if let (Some(from), Some(to)) = (at(&key), at(&over)) {
                    let item = c.items.remove(from);
                    c.items.insert(to, item);
                }
            }
            self.arrange();
        }
        self.redraw();
    }

    /// Let go: stay here, or move to the category under the mouse.
    fn drop_tile(&mut self, d: Drag) {
        let (view, files) = (self.view, self.cats().get(self.view).is_some_and(|c| c.files));
        if let Some(Side::View(to)) = self.side_at(d.at.0, d.at.1) {
            let fits = to != view && self.cats().get(to).is_some_and(|c| !c.files || !is_app(&d.key));
            if let (true, Some(cats)) = (fits, &mut self.categories) {
                if !cats[to].items.contains(&d.key) {
                    cats[to].items.push(d.key.clone());
                }
                if !files {
                    cats[view].items.retain(|k| *k != d.key);
                }
                self.arrange();
            }
        }
        self.save();
        self.redraw();
    }

    fn show_view(&mut self, view: usize) {
        self.view = view.min(self.settings_view() + 1);
        if self.view >= self.settings_view() {
            self.sheet.pins = crate::pins();
        }
        self.prompt = None;
        self.query.clear();
        self.scroll = 0;
        if self.cats().get(self.view).is_some_and(|c| c.files) {
            self.folders = apps::user_folders();
            let _ = self.jobs.send(Job::Recent);
        }
        if self.on_home() {
            let _ = self.jobs.send(Job::Recent);
            let _ = self.jobs.send(Job::Usage);
        }
        self.arrange();
        self.jump();
    }

    /// The display name, or None if the app is no longer installed.
    fn name_of(&self, key: &str) -> Option<String> {
        if is_app(key) {
            self.apps.iter().find(|a| a.key == key).map(|a| a.name.clone())
        } else {
            Some(file_name(key))
        }
    }

    fn add_tiles(&mut self, keys: &[Key], y: &mut i32, with_add: bool) {
        let (x0, inner) = self.columns();
        let (cw, ch) = (inner / COLUMNS, self.px(66 + self.set.tile));
        let mut n = 0;
        let place = |n: i32, y: i32| rect(x0 + n % COLUMNS * cw, y + n / COLUMNS * ch, cw, ch);
        for key in keys {
            if let Some(name) = self.name_of(key) {
                self.rows.push(Row { key: key.clone(), name, r: place(n, *y), kind: Kind::Tile, note: String::new() });
                n += 1;
            }
        }
        if with_add {
            self.rows.push(Row { key: String::new(), name: "Add file".into(), r: place(n, *y), kind: Kind::Add, note: String::new() });
            n += 1;
        }
        *y += (n + COLUMNS - 1) / COLUMNS * ch;
    }

    fn add_lines(&mut self, items: Vec<(Key, String)>, y: &mut i32) {
        let ((x0, inner), h) = (self.columns(), self.px(42));
        for (key, name) in items {
            self.rows.push(Row { key, name, r: rect(x0, *y, inner, h), kind: Kind::Line, note: String::new() });
            *y += h;
        }
    }

    /// Left edge and width of the main area.
    fn columns(&self) -> (i32, i32) {
        let x = self.px(SIDEBAR + 18);
        (x, self.size().0 - x - self.px(18))
    }

    fn arrange(&mut self) {
        self.rows.clear();
        self.headings.clear();
        self.page.spots.clear();
        let mut y = 0;
        let q = self.query.trim().to_lowercase();
        if self.on_home() {
            self.arrange_home();
            y = self.content - self.px(8);
        } else if self.on_settings() {
            self.arrange_settings(&mut y);
        } else if self.on_adding() {
            self.arrange_adding(&q, &mut y);
        } else if self.prompt.is_some() {
            // Nothing to list while a name is being typed.
        } else if self.on_clips() {
            let clips = if q.is_empty() { clipboard::list() } else { clipboard::search(&q) };
            self.add_lines(clips.into_iter().map(clip_line).collect(), &mut y);
        } else if !q.is_empty() {
            self.arrange_results(&q, &mut y);
        } else if let Some(c) = self.cats().get(self.view) {
            let (items, files) = (c.items.clone(), c.files);
            if files {
                let (folders, recent) = (self.folders.clone(), self.recent.clone());
                self.add_tiles(&folders, &mut y, false);
                self.headings.push(("Your files".into(), 0, y));
                y += self.px(34);
                self.add_tiles(&items, &mut y, true);
                if !recent.is_empty() {
                    self.headings.push(("Recent".into(), 0, y));
                    y += self.px(34);
                    self.add_lines(recent.into_iter().map(|k| (k.0.clone(), file_name(&k.0))).collect(), &mut y);
                }
            } else {
                self.add_tiles(&items, &mut y, true);
            }
        } else {
            let all = self.apps.iter().map(|a| (a.key.clone(), a.name.clone())).collect();
            self.add_lines(all, &mut y);
        }
        self.content = y + self.px(8);
        self.scroll_to(self.scroll);
        self.selected = if q.is_empty() || !self.searching() { None } else { (!self.rows.is_empty()).then_some(0) };
        self.redraw();
    }

    /// Showing what was found, rather than a page or a name being typed?
    fn on_results(&self) -> bool {
        !self.query.trim().is_empty() && self.prompt.is_none() && !self.on_adding() && !self.on_clips()
    }

    /// Everything that matches, best first, each with a word on what it is.
    fn arrange_results(&mut self, q: &str, y: &mut i32) {
        let typed = self.query.trim().to_string();
        let mut lines: Vec<(Key, String, String)> = vec![];
        let note = String::from;
        if let Some((secs, label)) = timers::parse(&self.query) {
            let name = format!("Start timer: {}{}", timers::in_words(secs), if label.is_empty() { String::new() } else { format!(" ({label})") });
            lines.push((format!("timer:{secs}:{label}"), name, note("Timer")));
        }
        // "note buy milk" adds a note.
        if let Some((_, text)) = self.query.trim_start().split_once(' ').filter(|p| p.0.eq_ignore_ascii_case("note") && !p.1.trim().is_empty()) {
            lines.push((format!("note:{}", text.trim()), format!("Add note: {}", text.trim()), note("Note")));
        }
        if let Some(v) = find::sum(q).or_else(|| find::convert(q)) {
            let number = v.split(' ').next().unwrap_or(&v);
            lines.push((format!("calc:{number}"), format!("= {v}"), note("Enter to copy")));
        }
        if let Some(a) = find::address(&typed) {
            lines.push((format!("web:{a}"), format!("Open {typed}"), note("Website")));
        }
        if let Some(p) = find::path(&typed) {
            lines.push((p.clone(), p, note("Open")));
        }

        // Apps, files and settings together: by how well they match, and among
        // equals the apps used most.
        let mut found: Vec<(u8, usize, Key, String, String)> = vec![];
        let kind = |k: &str| if is_app(k) { note("App") } else { Path::new(k).parent().map_or(String::new(), |p| file_name(&p.to_string_lossy())) };
        for a in &self.apps {
            if let Some(r) = categories::rank(&a.name, q) {
                let id = a.key.get(4..).unwrap_or("").to_lowercase();
                let used = self.page.usage.iter().position(|u| u.id == id).unwrap_or(999);
                found.push((r * 4, used, a.key.clone(), a.name.clone(), kind(&a.key)));
            }
        }
        for (r, page, name) in find::pages(q).into_iter().take(4) {
            found.push((r * 4 + 1, 0, format!("page:{page}"), name.into(), note("Windows settings")));
        }
        for (what, name) in find::commands(q) {
            found.push((1, 0, format!("cmd:{what}"), name.into(), note("Command")));
        }
        let mine = self.cats().iter().flat_map(|c| &c.items).chain(self.recent.iter().map(|r| &r.0)).filter(|k| !is_app(k));
        for k in mine {
            if let Some(r) = categories::rank(&file_name(k), q) {
                found.push((r * 4 + 2, 0, k.clone(), file_name(k), kind(k)));
            }
        }
        // Found on disk a moment later; until then the last ones that still fit.
        for (i, k) in self.files.1.iter().enumerate() {
            if let Some(r) = categories::rank(&file_name(k), q) {
                found.push((r * 4 + 3, i, k.clone(), file_name(k), kind(k)));
            }
        }
        found.sort_by_key(|f| (f.0, f.1));
        for (.., key, name, about) in found {
            if !lines.iter().any(|l| l.0 == key) {
                lines.push((key, name, about));
            }
        }
        if let Some((program, args)) = find::program(&typed) {
            let run = (format!("run:{program}|{args}"), format!("Run {typed}"), note("Program"));
            let at = lines.iter().position(|l| !is_app(&l.0)).unwrap_or(lines.len());
            lines.insert(at, run);
        }
        let clips = if q.chars().count() > 1 { clipboard::search(q) } else { vec![] };
        lines.extend(clips.into_iter().take(3).map(clip_line).map(|(k, n)| (k, n, note("Copied"))));
        lines.push((format!("web:{}", find::web(&typed)), format!("Search the web for \u{201c}{typed}\u{201d}"), note("Google")));

        let notes: Vec<String> = lines.iter().map(|l| l.2.clone()).collect();
        self.add_lines(lines.into_iter().map(|l| (l.0, l.1)).collect(), y);
        for (row, note) in self.rows.iter_mut().zip(notes) {
            row.note = note;
        }
        if self.files.0 != q {
            let _ = self.finder.send(q.into());
        }
    }

    fn scroll_to(&mut self, y: i32) {
        let (top, bottom) = self.body();
        self.scroll = y.min(self.content - (bottom - top)).max(0);
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        let (top, bottom) = self.body();
        if y < top || y >= bottom {
            return None;
        }
        self.rows.iter().position(|r| inside(&r.r, x, y - top + self.motion.scroll.at.round() as i32))
    }

    fn move_selection(&mut self, dx: i32, dy: i32) {
        let next = match self.selected.and_then(|i| self.rows.get(i)) {
            None => (!self.rows.is_empty()).then_some(0),
            Some(c) => {
                let mid = |r: &RECT| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                let from = mid(&c.r);
                self.rows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, r)| {
                        let to = mid(&r.r);
                        let (x, y) = (to.0 - from.0, to.1 - from.1);
                        if dy != 0 {
                            (y * dy > 0).then_some((y.abs(), x.abs(), i))
                        } else {
                            (y == 0 && x * dx > 0).then_some((x.abs(), 0, i))
                        }
                    })
                    .min()
                    .map(|t| t.2)
                    .or(self.selected)
            }
        };
        self.selected = next;
        self.by_wheel = false;
        if let Some(r) = next.and_then(|i| self.rows.get(i)).map(|r| r.r) {
            let (top, bottom) = self.body();
            if r.top < self.scroll {
                self.scroll_to(if next == Some(0) { 0 } else { r.top });
            } else if r.bottom > self.scroll + bottom - top {
                self.scroll_to(r.bottom - (bottom - top));
            }
        }
        self.redraw();
    }

    fn icon_size(&self, kind: Kind) -> i32 {
        self.px(if kind == Kind::Line { 24 } else { self.set.tile })
    }

    /// Move everything one frame along.
    fn advance(&mut self) {
        let (top, bottom) = self.body();
        let hot = self.side_at(self.mouse.0, self.mouse.1);
        let sides = self.sidebar();
        let searching = self.searching();
        let spot = self.spot_at(self.mouse.0, self.mouse.1).filter(|_| self.selected.is_none());
        let card = self.selected.and_then(|i| self.rows.get(i)).map(|r| self.card(r));
        let (open, scroll) = (self.open, self.scroll as f32);
        let tab = sides.iter().find(|s| s.0 == Side::View(self.view.min(self.settings_view()))).map(|s| s.1.top as f32);
        let m = &mut self.motion;
        let f = &mut m.frames;
        f.begin();
        f.fade(&mut m.shown, open, if open { anim::NORMAL } else { anim::QUICK });
        f.fade(&mut m.page, true, anim::NORMAL);
        f.ease(&mut m.scroll, scroll, anim::NORMAL, 0.05);
        if let Some(c) = card {
            let to = [c.left, c.top, c.right, c.bottom].map(|v| v as f32);
            if m.card_on.at < 0.05 {
                m.card = to.map(Spring::new); // it was hidden, so appear in place
            }
            for (v, to) in m.card.iter_mut().zip(to) {
                f.ease(v, to, anim::QUICK, 0.05);
            }
        }
        f.fade(&mut m.card_on, card.is_some(), anim::QUICK);
        for r in self.rows.iter().filter(|r| r.kind == Kind::Tile) {
            let to = [r.r.left as f32, r.r.top as f32];
            let at = m.tiles.entry(r.key.clone()).or_insert(to.map(Spring::new));
            if let Some(d) = self.drag.as_ref().filter(|d| d.moving && d.key == r.key) {
                let y = (d.at.1 - d.grab.1 - top) as f32 + m.scroll.at;
                *at = [(d.at.0 - d.grab.0) as f32, y].map(Spring::new); // under the mouse
            } else {
                for (v, to) in at.iter_mut().zip(to) {
                    f.ease(v, to, anim::NORMAL, 0.05);
                }
            }
        }
        if let Some(y) = tab {
            if m.tab_on.at < 0.05 {
                m.tab = Spring::new(y);
            }
            f.ease(&mut m.tab, y, anim::NORMAL, 0.05);
        }
        f.fade(&mut m.tab_on, !searching, anim::NORMAL);
        m.hover.resize(sides.len(), Spring::default());
        for (v, (side, _)) in m.hover.iter_mut().zip(&sides) {
            f.fade(v, hot == Some(*side), anim::QUICK);
        }
        // While the list rolls under a still mouse, follow what's below it.
        if self.by_wheel && self.motion.scroll.at != scroll && self.mouse.1 >= top && self.mouse.1 < bottom {
            self.selected = self.row_at(self.mouse.0, self.mouse.1).or(self.selected.filter(|_| !self.on_home()));
        }
        let chosen = self.selected.and_then(|i| self.rows.get(i)).filter(|r| r.kind == Kind::Tile).map(|r| r.key.clone());
        let m = &mut self.motion;
        if let Some(k) = &chosen {
            m.lift.entry(k.clone()).or_default();
        }
        for (k, v) in &mut m.lift {
            m.frames.fade(v, chosen.as_ref() == Some(k), anim::QUICK);
        }
        m.lift.retain(|k, v| v.at > 0.0 || chosen.as_ref() == Some(k));
        self.advance_page(spot);
        if self.on_settings() {
            self.advance_settings();
        }
    }

    fn card(&self, row: &Row) -> RECT {
        let (r, gap) = (row.r, self.px(if row.kind == Kind::Line { 1 } else { 4 }));
        rect(r.left + gap, r.top + gap, r.right - r.left - gap * 2, r.bottom - r.top - gap * 2)
    }

    /// Returns true if something is still moving.
    fn paint(&mut self, dc: HDC) -> bool {
        if self.paint_turn(dc) {
            return false;
        }
        self.page.stale.set(false);
        let (w, h) = self.size();
        if self.canvas.as_ref().is_none_or(|c| (c.w, c.h) != (w, h)) {
            self.canvas = Canvas::new(w, h, self.backdrop.take());
        }
        let Some(mut c) = self.canvas.take() else { return false };
        self.advance();
        self.page.turning = self.turn() && self.on_home() && self.open;
        let (shown, page) = (self.motion.shown.at, self.motion.page.at);
        // The window itself stays put (moving glass is slow); what's in it
        // rises into place while everything fades in.
        let rise = (1.0 - shown) * self.px(if self.on_top { -28 } else { 28 }) as f32;
        c.opacity = shown;
        let t = self.theme;
        let [text, small, heading, glyph, bold] = self.fonts;
        let radius = self.px(10) as f32;
        let shade = if t.light { (0xFFFFFF, 0.35) } else { (0x000000, 0.20) };
        c.glass(&t, Some((self.px(SIDEBAR), shade.0, shade.1 * 0.5)));

        // Sidebar
        c.shift = (0.0, rise);
        let searching = self.searching();
        let typing = searching || (self.prompt.is_none() && !self.query.is_empty());
        let tint = self.cats().get(self.view).map_or(if self.on_clips() { CLIPS } else if self.view >= self.settings_view() { SETTINGS } else { ALL_APPS }, |c| c.look().1);
        let y = self.motion.tab.at;
        let tab = [self.px(12) as f32, y, self.px(SIDEBAR - 12) as f32, y + self.px(38) as f32];
        c.fade_at(tab, radius, tint, 0.45 * self.motion.tab_on.at);
        for (i, (side, r)) in self.sidebar().into_iter().enumerate() {
            let hover = self.motion.hover.get(i).map_or(0.0, |h| h.at);
            let (code, colors, label) = match side {
                Side::View(i) => match self.cats().get(i) {
                    Some(cat) => {
                        let (g, colors) = cat.look();
                        (g, colors, cat.name.clone())
                    }
                    None if i == self.settings_view() => ("\u{E713}", SETTINGS, "Settings".to_string()),
                    None if i > self.cats().len() => ("\u{E77F}", CLIPS, "Clipboard".to_string()),
                    None => ("\u{E71D}", ALL_APPS, "All apps".to_string()),
                },
                Side::New => ("\u{E710}", (t.dim, t.dim), "New category".to_string()),
                Side::Me => {
                    c.round(r, radius, t.fg, 0.08 * hover);
                    continue;
                }
                Side::Power => {
                    c.round(r, radius, t.fg, 0.12 * hover);
                    c.text(glyph, "\u{E7E8}", r, t.fg, DT_CENTER);
                    continue;
                }
            };
            c.round(r, radius, t.fg, 0.10 * hover);
            let chip = rect(r.left + self.px(6), r.top + self.px(6), self.px(26), self.px(26));
            let fg = if side == Side::New {
                c.text(glyph, code, chip, t.dim, DT_CENTER);
                t.dim
            } else {
                c.fade(chip, self.px(8) as f32, colors, 1.0);
                c.text(glyph, code, chip, 0xFFFFFF, DT_CENTER);
                t.fg
            };
            let x = chip.right + self.px(10);
            c.text(text, &label, rect(x, r.top, r.right - self.px(6) - x, r.bottom - r.top), fg, DT_LEFT);
        }
        let me = rect(self.px(16), h - self.px(46), self.px(30), self.px(30));
        c.fade(me, self.px(15) as f32, (t.wash[0], t.wash[2]), 1.0);
        let face = self.page.pics.get(&crate::home::Pic::SmallFace);
        let name = if self.page.prefs.name.is_empty() { &self.user } else { &self.page.prefs.name };
        let initial: String = name.chars().take(1).flat_map(char::to_uppercase).collect();
        match face {
            Some(f) => c.icon(f, me),
            None => c.text(text, &initial, me, 0xFFFFFF, DT_CENTER),
        }
        let x = me.right + self.px(10);
        c.text(text, name, rect(x, me.top, self.px(SIDEBAR - 50) - x, self.px(30)), t.fg, DT_LEFT);

        // Search box
        let (x0, inner) = self.columns();
        let s = rect(x0, self.px(20), inner, self.px(40));
        c.round(s, self.px(20) as f32, shade.0, shade.1 + 0.05);
        c.text(glyph, "\u{E721}", rect(s.left + self.px(14), s.top, self.px(20), self.px(40)), t.dim, DT_CENTER);
        let x = s.left + self.px(44);
        let room = s.right - self.px(18) - x;
        if !typing {
            let hint = match self.prompt {
                None if self.on_clips() => "Search what you copied",
                None if self.on_adding() => "Search your apps",
                None | Some(Prompt::Note(_)) => "Search apps, files, settings or the web",
                Some(Prompt::City) => "City for the weather",
                Some(Prompt::Name) => "Your name",
                Some(_) => "Category name",
            };
            c.text(text, hint, rect(x + self.px(3), s.top, room, self.px(40)), t.dim, DT_LEFT);
        } else {
            c.text(text, &self.query, rect(x, s.top, room, self.px(40)), t.fg, DT_LEFT);
        }
        if !matches!(self.prompt, Some(Prompt::Note(_))) {
            let caret = x + c.text_width(text, &self.query).min(room);
            c.round(rect(caret, s.top + self.px(12), self.px(1).max(1), self.px(16)), 0.0, t.fg, 0.9);
        }

        // Title
        let title = match self.prompt {
            Some(Prompt::City) => "Weather city".to_string(),
            Some(Prompt::NewCategory) => "New category".into(),
            Some(Prompt::Rename(_)) => "Rename category".into(),
            Some(Prompt::Name) => "Change name".into(),
            _ if self.on_home() => String::new(), // it has a greeting instead
            Some(Prompt::Note(_)) => String::new(),
            None if self.on_adding() => "Add to the taskbar".into(),
            None if searching => "Results".into(),
            None if self.on_settings() => "Settings".into(),
            None => self.cats().get(self.view).map_or(if self.on_clips() { "Clipboard" } else { "All apps" }.into(), |c| c.name.clone()),
        };
        c.opacity = shown * page;
        let settle = rise + (1.0 - page) * self.px(18) as f32;
        c.shift = (0.0, settle);
        c.text(heading, &title, rect(x0 + self.px(8), self.px(72), inner, self.px(36)), t.fg, DT_LEFT);

        // Scrolling part
        let (top, bottom) = self.body();
        c.clip(top + rise.round() as i32, bottom + rise.round() as i32);
        // Rows keep their own coordinates; the shift scrolls them, smoothly.
        let shift = top as f32 - self.motion.scroll.at + settle;
        c.shift = (0.0, shift);
        if self.on_home() {
            self.paint_page(&mut c);
        } else if self.on_settings() {
            self.paint_settings(&mut c);
        }
        let up = self.px(3) as f32;
        let raised = self.selected.and_then(|i| self.motion.lift.get(&self.rows.get(i)?.key)).map_or(0.0, |v| v.at * up);
        let [l, a, r, b] = self.motion.card.map(|v| v.at);
        c.fade_at([l, a - raised, r, b - raised], radius, (t.wash[0], t.wash[1]), 0.42 * self.motion.card_on.at);
        for (label, x, y) in &self.headings {
            c.text(bold, label, rect(x0 + x + self.px(8), *y, inner - x, self.px(28)), t.fg, DT_LEFT);
        }
        if self.rows.is_empty() && !self.on_settings() {
            let label = if self.prompt.is_some() {
                "Type it above, then press Enter"
            } else if self.on_clips() && self.query.is_empty() {
                "Text you copy will show up here"
            } else if self.apps.is_empty() {
                "Loading apps..."
            } else {
                "Nothing found"
            };
            c.text(text, label, rect(x0, self.px(60), inner, self.px(30)), t.dim, DT_CENTER);
        }
        let mut missing: Vec<(Key, i32)> = self.wanted.take();
        let held = self.drag.as_ref().filter(|d| d.moving).map(|d| &d.key);
        let is_held = |r: &&Row| r.kind == Kind::Tile && Some(&r.key) == held;
        for row in self.rows.iter().filter(|r| !is_held(r)).chain(self.rows.iter().filter(is_held)) {
            let r = row.r;
            c.shift = (0.0, shift);
            if row.kind == Kind::Tile {
                if let Some([tx, ty]) = self.motion.tiles.get(&row.key) {
                    c.shift = (tx.at - r.left as f32, shift + ty.at - r.top as f32);
                }
            }
            let lift = self.motion.lift.get(&row.key).map_or(0.0, |v| v.at);
            c.shift.1 -= lift * up;
            if is_held(&row) {
                c.clip(0, h); // it can be carried over to the sidebar
                c.fade(self.card(row), radius, (t.wash[0], t.wash[1]), 0.75);
            } else if r.bottom as f32 + shift <= top as f32 || r.top as f32 + shift >= bottom as f32 {
                continue;
            }
            let size = self.icon_size(row.kind);
            let card = self.card(row);
            if row.kind != Kind::Line {
                c.round(card, radius, t.fg, 0.06);
            }
            let spot = if row.kind == Kind::Line {
                rect(r.left + self.px(10), r.top, size, r.bottom - r.top)
            } else {
                rect(r.left, card.top + self.px(14), r.right - r.left, size)
            };
            if let (Kind::Tile, Some(Some(rgb))) = (row.kind, self.colors.get(&row.key)) {
                // A pool of the icon's own colour behind it.
                let middle = ((spot.left + spot.right) as f32 / 2.0, (spot.top + spot.bottom) as f32 / 2.0);
                c.glow(middle, self.px(self.set.tile + 6) as f32, *rgb, 0.30 + 0.28 * lift);
            }
            if row.kind == Kind::Add {
                c.text(glyph, "\u{E710}", spot, t.dim, DT_CENTER);
            } else if let Some(s) = symbol(&row.key) {
                c.text(glyph, s, spot, t.fg, DT_CENTER);
            } else {
                let key = (row.key.clone(), size);
                match self.icons.get(&key) {
                    Some(Some(icon)) => c.icon_at(icon, spot, 1.0 + 0.07 * lift),
                    Some(None) => {}
                    None => missing.push(key),
                }
            }
            if row.kind == Kind::Line {
                let x = spot.right + self.px(14);
                let end = r.right - self.px(10);
                let when = c.text_width(small, &row.note);
                c.text(small, &row.note, rect(end - when - self.px(6), r.top, when + self.px(6), r.bottom - r.top), t.dim, DT_RIGHT);
                let room = end - x - if when > 0 { when + self.px(10) } else { 0 };
                c.text(text, &row.name, rect(x, r.top, room, r.bottom - r.top), t.fg, DT_LEFT);
            } else {
                let label = rect(card.left + self.px(5), spot.bottom + self.px(10), card.right - card.left - self.px(10), self.px(20));
                c.text(small, &row.name, label, if row.kind == Kind::Add { t.dim } else { t.fg }, DT_CENTER);
            }
        }
        c.clip(0, h);
        c.shift = (0.0, 0.0);
        let view = bottom - top;
        if self.content > view {
            let len = (view * view / self.content).max(self.px(28));
            let y = top as f32 + (view - len) as f32 * self.motion.scroll.at / (self.content - view) as f32;
            let x = (w - self.px(10)) as f32;
            c.fade_at([x, y, x + self.px(4) as f32, y + len as f32], self.px(2) as f32, (t.fg, t.fg), 0.25);
        }

        c.show(dc);
        self.canvas = Some(c);
        for key in missing.into_iter().rev() {
            if self.waiting.insert(key.clone()) {
                let _ = self.jobs.send(Job::Icon(key.0, key.1));
            }
        }
        self.motion.frames.end()
    }

    fn save(&self) {
        categories::save(self.cats());
    }
}

/// Every app Windows would list, found on a separate thread.
fn scan(hwnd: HWND, targets: bool, known: HashMap<Key, Pin>) {
    let target = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let list = Box::into_raw(Box::new(installed(targets, known).unwrap_or_default()));
        if PostMessageW(Some(HWND(target as _)), WM_APPS_READY, WPARAM(0), LPARAM(list as isize)).is_err() {
            drop(Box::from_raw(list));
        }
        CoUninitialize();
    });
}

/// `targets` also looks up what each shortcut runs, to help sort them.
fn installed(targets: bool, mut known: HashMap<Key, Pin>) -> windows::core::Result<Vec<Entry>> {
    unsafe {
        let folder: IShellItem = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let mut out = Vec::new();
        loop {
            let mut one = [None];
            if items.Next(&mut one, None).is_err() {
                break;
            }
            let Some(item) = one[0].take() else { break };
            let read = |kind| {
                let s: PWSTR = item.GetDisplayName(kind).ok()?;
                let v = s.to_string().ok();
                CoTaskMemFree(Some(s.0 as _));
                v
            };
            if let (Some(name), Some(id)) = (read(SIGDN_NORMALDISPLAY), read(SIGDN_PARENTRELATIVEPARSING)) {
                if !name.to_lowercase().starts_with("uninstall") {
                    let target = if targets { apps::shortcut_target(&item) } else { String::new() };
                    let key = format!("app:{id}");
                    let pin = known.remove(&key).unwrap_or_else(|| apps::as_pin(&key));
                    out.push(Entry { key, name, target, pin });
                }
            }
        }
        out.sort_by_cached_key(|e| e.name.to_lowercase());
        Ok(out)
    }
}

fn user_name() -> String {
    let mut buf = [0u16; 128];
    let mut n = buf.len() as u32;
    let ok = unsafe { GetUserNameExW(NameDisplay, Some(PWSTR(buf.as_mut_ptr())), &mut n) };
    if ok && n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        std::env::var("USERNAME").unwrap_or_default()
    }
}

pub fn create(bar: HWND, inst: HINSTANCE) -> windows::core::Result<()> {
    unsafe {
        let class = w!("LightBarStart");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        });
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        let hwnd = CreateWindowExW(ex, class, w!("Start"), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None)?;
        MENU.with(|m| {
            *m.borrow_mut() = Some(Menu {
                hwnd,
                bar,
                dpi: 96,
                on_top: false,
                theme: Theme::read(),
                fonts: Default::default(),
                canvas: None,
                backdrop: None,
                apps: vec![],
                scanned: None,
                categories: categories::load(),
                folders: vec![],
                recent: vec![],
                page: Page::load(),
                colors: HashMap::new(),
                view: 0,
                prompt: None,
                icons: HashMap::new(),
                query: String::new(),
                rows: vec![],
                headings: vec![],
                content: 0,
                scroll: 0,
                selected: None,
                mouse: (-1, -1),
                user: user_name(),
                open: false,
                by_wheel: false,
                motion: Motion {
                    frames: Frames::new("menu"),
                    shown: Spring::default(),
                    page: Spring::new(1.0),
                    scroll: Spring::default(),
                    card: Default::default(),
                    card_on: Spring::default(),
                    tab: Spring::default(),
                    tab_on: Spring::default(),
                    hover: vec![],
                    tiles: HashMap::new(),
                    lift: HashMap::new(),
                },
                jobs: loader::start(hwnd, WM_LOADED),
                waiting: HashSet::new(),
                drag: None,
                before: HWND::default(),
                set: apps::Settings::load(),
                sheet: Default::default(),
                wanted: Default::default(),
                finder: find::start(hwnd, WM_FOUND),
                files: Default::default(),
            })
        });
    }
    Ok(())
}

pub fn is_open() -> bool {
    with(|m| m.open).unwrap_or(false)
}

/// Put the menu next to the bar.
fn place() {
    let Some((hwnd, on_top, left, w, h, gap)) = with(|m| (m.hwnd, m.on_top, m.set.left, m.px(WIDTH), m.px(HEIGHT), m.px(8))) else { return };
    let b = crate::bar_place();
    unsafe {
        let space = if on_top { GetSystemMetrics(SM_CYSCREEN) - b.bottom } else { b.top };
        let h = h.min(space - gap * 2);
        let x = if left { b.left } else { (b.left + b.right - w) / 2 };
        let y = if on_top { b.bottom + gap } else { b.top - gap - h };
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
    }
    with(|m| m.arrange());
}

/// Open the menu next to the bar, or close it if it is already open.
pub fn toggle(bar_dpi: i32, bar_on_top: bool) {
    if is_open() {
        return close();
    }
    let song = crate::song();
    let set = crate::settings();
    crate::reveal();
    let Some((hwnd, bar)) = with(|m| {
        if let Some(s) = set {
            m.set = s;
        }
        m.sheet.sliding = None;
        if m.dpi != bar_dpi || m.fonts[0].is_invalid() {
            m.dpi = bar_dpi;
            m.canvas = None;
            m.icons.clear();
            for f in m.fonts {
                unsafe {
                    let _ = DeleteObject(f.into());
                }
            }
            let ui = w!("Segoe UI Variable Text");
            m.fonts = [
                make_font(ui, m.px(14), 400),
                make_font(ui, m.px(12), 400),
                make_font(w!("Segoe UI Variable Display"), m.px(22), 600),
                make_font(w!("Segoe Fluent Icons"), m.px(16), 400),
                make_font(ui, m.px(14), 600),
            ];
            m.page.rest();
            m.load_pictures();
        }
        m.theme = Theme::read();
        m.theme.apply(m.hwnd, true);
        m.page.rest(); // the colours may have changed
        m.page.notice = "";
        m.on_top = bar_on_top;
        m.drag = None;
        m.before = crate::taskbar::window_in_use();
        m.mouse = (-1, -1);
        let _ = m.finder.send(String::new()); // get the list of files ready
        // Look again now and then, so newly installed apps show up.
        if m.scanned.is_none_or(|t| t.elapsed().as_secs() > 60) {
            m.scanned = Some(Instant::now());
            let known = m.apps.iter().map(|a| (a.key.clone(), a.pin.clone())).collect();
            scan(m.hwnd, m.categories.is_none(), known);
        }
        (m.hwnd, m.bar)
    }) else {
        return;
    };
    place();
    unsafe {
        with(|m| {
            m.open = true;
            m.set_song(song);
            m.show_view(0);
            m.motion.page = Spring::new(1.0); // the whole menu is rising already
            m.motion.tab_on = Spring::default();
        });
        crate::show_over_game(true);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        crate::take_focus(hwnd);
        let _ = InvalidateRect(Some(bar), None, false);
    }
}

/// Start closing. The window goes away once it has faded out.
pub fn close() {
    with(|m| {
        if std::mem::take(&mut m.open) {
            m.redraw();
            unsafe {
                let _ = InvalidateRect(Some(m.bar), None, false);
            }
        }
    });
}

/// After each frame: ask for the next one, or put the window away when closed.
fn after_paint(hwnd: HWND, moving: bool) {
    if moving {
        with(|m| m.page.stale.set(true));
        return anim::next_frame(hwnd);
    }
    if let Some(Some(part)) = with(|m| m.turning_part()) {
        return anim::next_frame_of(hwnd, Some(part));
    }
    if with(|m| !m.open && m.motion.shown.at == 0.0) == Some(true) {
        let before = with(|m| m.before).unwrap_or_default();
        unsafe {
            if GetForegroundWindow() == hwnd {
                // Some games minimize themselves when another window opens.
                if IsIconic(before).as_bool() {
                    let _ = ShowWindowAsync(before, SW_RESTORE);
                }
                let _ = SetForegroundWindow(before); // carry on where the user was
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
            crate::show_over_game(false);
        }
        // Give the memory back; keep only the big icons for a quick reopen.
        with(|m| {
            m.backdrop = m.canvas.take().and_then(Canvas::into_backdrop);
            let tile = m.icon_size(Kind::Tile);
            m.icons.retain(|k, _| k.1 == tile);
            m.page.rest();
        });
    }
}

fn start_prompt(p: Prompt) {
    with(|m| {
        m.prompt = Some(p);
        m.query = match p {
            Prompt::Rename(i) => m.cats().get(i).map(|c| c.name.clone()).unwrap_or_default(),
            Prompt::Name => m.name(),
            _ => String::new(),
        };
        m.scroll = 0;
        m.arrange();
        m.jump();
    });
}

/// Open the menu ready to type a new city for the weather.
pub fn ask_city(bar_dpi: i32, bar_on_top: bool) {
    if !is_open() {
        toggle(bar_dpi, bar_on_top);
    }
    start_prompt(Prompt::City);
}

/// Enter was pressed while typing a name. Returns false if there was no prompt.
fn finish_prompt() -> bool {
    let Some(Some((prompt, typed))) = with(|m| m.prompt.map(|p| (p, m.query.trim().to_string()))) else {
        return false;
    };
    if let Prompt::Note(i) = prompt {
        with(|m| m.finish_note(i));
        return true;
    }
    if typed.is_empty() {
        return true;
    }
    if prompt == Prompt::City {
        close();
        crate::set_city(typed);
        return true;
    }
    with(|m| {
        let view = match (prompt, m.categories.as_mut()) {
            (Prompt::Name, _) => {
                m.page.prefs.name = typed.chars().take(30).collect();
                m.page.prefs.save();
                0
            }
            (Prompt::Rename(i), Some(cats)) if i < cats.len() => {
                cats[i].name = typed;
                i
            }
            (Prompt::NewCategory, Some(cats)) => {
                // Goes just above Files, which stays last.
                let at = cats.iter().position(|c| c.files).unwrap_or(cats.len());
                cats.insert(at, Category { name: typed, items: vec![], files: false });
                at
            }
            _ => 0,
        };
        m.save();
        m.show_view(view);
    });
    true
}

fn open_selected(hwnd: HWND) {
    if finish_prompt() {
        return;
    }
    let row = with(|m| m.selected.and_then(|i| m.rows.get(i)).map(|r| (r.key.clone(), r.kind))).flatten();
    match row {
        Some((_, Kind::Add)) => add_file(hwnd),
        Some((key, _)) if with(|m| m.on_adding()) == Some(true) => prefs::choose(hwnd, &key),
        Some((key, _)) if key.starts_with("clip:") => use_clip(hwnd, &key, true),
        Some((key, _)) if key.starts_with("note:") => {
            page::add_note(&key[5..]);
            with(|m| m.show_view(0));
        }
        Some((key, _)) if key.starts_with("timer:") => {
            let mut parts = key.splitn(3, ':').skip(1);
            if let Some(secs) = parts.next().and_then(|s| s.parse().ok()) {
                crate::add_timer(secs, parts.next().unwrap_or(""));
            }
            close();
        }
        Some((key, _)) if do_found(hwnd, &key) => {}
        Some((key, _)) => {
            close();
            apps::launch(&key);
        }
        None => {}
    }
}

/// Lines in the results that aren't apps or files. False if it is one of those.
fn do_found(hwnd: HWND, key: &str) -> bool {
    let Some((kind @ ("calc" | "page" | "web" | "run" | "cmd"), what)) = key.split_once(':') else { return false };
    if kind == "calc" {
        clipboard::put(hwnd, what);
    }
    close();
    match kind {
        "page" => crate::quick::open_settings(what),
        "web" => apps::launch(what),
        "run" => {
            let (program, args) = what.split_once('|').unwrap_or((what, ""));
            apps::launch_with(program, args);
        }
        "cmd" => command(what),
        _ => {}
    }
    true
}

/// Lock, restart and so on, from the search box or the power menu.
fn command(what: &str) {
    let shutdown = |args: &str| unsafe {
        ShellExecuteW(None, None, w!("shutdown.exe"), &HSTRING::from(args), None, SW_HIDE);
    };
    match what {
        "lock" => unsafe {
            let _ = LockWorkStation();
        },
        "sleep" => unsafe {
            let _ = SetSuspendState(false, false, false);
        },
        "sign out" => shutdown("/l"),
        "restart" => shutdown("/r /t 0"),
        "shut down" | "shutdown" => shutdown("/s /t 0"),
        "empty recycle bin" => unsafe {
            let _ = SHEmptyRecycleBinW(None, None, 0); // Windows asks first
        },
        "screenshot" => crate::screenshot(),
        "show desktop" => crate::press_win_plus(VK_D),
        _ => {}
    }
}

fn add_file(hwnd: HWND) {
    let choice = menu::run(hwnd, &[(1, "File...".to_string()), (2, "Folder...".into())]);
    if choice == 0 {
        return;
    }
    let Some((view, dpi, on_top)) = with(|m| (m.view, m.dpi, m.on_top)) else { return };
    close();
    let picked = apps::pick(choice == 2);
    with(|m| {
        if let (Some(p), Some(c)) = (picked, m.categories.as_mut().and_then(|c| c.get_mut(view))) {
            if !c.items.contains(&p) {
                c.items.push(p);
            }
            m.save();
        }
    });
    if !is_open() {
        toggle(dpi, on_top);
    }
    with(|m| m.show_view(view));
}

/// Copy something from the history again and, if asked, paste it where the
/// user was typing.
fn use_clip(hwnd: HWND, key: &str, paste: bool) {
    let Some(id) = key.strip_prefix("clip:").and_then(|i| i.parse().ok()) else { return };
    let copied = clipboard::copy(hwnd, id);
    let before = with(|m| m.before).unwrap_or_default();
    close();
    if copied && paste {
        crate::paste_into(before);
    }
}

fn clip_menu(hwnd: HWND, key: &str) {
    let items = [(1, "Paste".to_string()), (2, "Copy".into()), (0, String::new()), (3, "Remove".into()), (4, "Clear all".into())];
    match menu::run(hwnd, &items) {
        1 => use_clip(hwnd, key, true),
        2 => use_clip(hwnd, key, false),
        n @ (3 | 4) => {
            if n == 4 {
                clipboard::clear();
            } else if let Some(id) = key.strip_prefix("clip:").and_then(|i| i.parse().ok()) {
                clipboard::remove(id);
            }
            with(|m| m.arrange());
        }
        _ => {}
    }
}

/// Right-click on an app or file: open it, or choose its categories.
fn item_menu(hwnd: HWND) {
    let found = with(|m| {
        let r = m.rows.get(m.selected?).filter(|r| r.kind != Kind::Add)?;
        let cats: Vec<_> = m
            .cats()
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.files || !is_app(&r.key))
            .map(|(i, c)| (100 + i, tick(c.items.contains(&r.key), &c.name)))
            .collect();
        Some((r.key.clone(), cats))
    });
    let Some(Some((key, cats))) = found else { return };
    if key.starts_with("clip:") {
        return clip_menu(hwnd, &key);
    }
    if ["timer:", "note:", "back:", "pick:", "calc:", "page:", "web:", "run:", "cmd:"].iter().any(|p| key.starts_with(p)) {
        return;
    }
    let mut items = vec![(1, "Open".to_string())];
    if is_app(&key) {
        items.push((4, "Run as administrator".into()));
    }
    // For an installed app this is where its program is.
    let place = if is_app(&key) { apps::as_pin(&key).key } else { key.clone() };
    if !is_app(&place) {
        items.push((2, "Show in folder".into()));
    }
    items.push((3, if prefs::is_pinned(&key) { "Remove from taskbar" } else { "Add to taskbar" }.into()));
    if is_app(&key) {
        items.push((5, "Uninstall...".into()));
    }
    items.push((0, String::new()));
    items.extend(cats);
    match menu::run(hwnd, &items) {
        0 => {}
        1 => {
            close();
            apps::launch(&key);
        }
        2 => {
            close();
            apps::show_in_folder(&place);
        }
        4 => {
            close();
            apps::launch_as_admin(&key);
        }
        5 => {
            close();
            crate::quick::open_settings("appsfeatures");
        }
        3 => {
            prefs::switch_pin(&key);
            with(|m| {
                if m.on_adding() {
                    m.sheet.pins = crate::pins();
                    m.arrange();
                }
            });
        }
        id => {
            with(|m| {
                if let Some(c) = m.categories.as_mut().and_then(|c| c.get_mut(id - 100)) {
                    match c.items.iter().position(|k| *k == key) {
                        Some(i) => drop(c.items.remove(i)),
                        None => c.items.push(key),
                    }
                }
                m.save();
                m.arrange();
            });
        }
    }
}

fn category_menu(hwnd: HWND, i: usize) {
    let Some(Some(files)) = with(|m| m.cats().get(i).map(|c| c.files)) else { return };
    let mut items = vec![(1, "Rename...".to_string())];
    if !files {
        items.push((2, "Delete category".into()));
    }
    match menu::run(hwnd, &items) {
        1 => start_prompt(Prompt::Rename(i)),
        2 => {
            // Only the grouping goes; the apps and files themselves are untouched.
            with(|m| {
                if let Some(c) = &mut m.categories {
                    c.remove(i);
                }
                m.save();
                m.show_view(0);
            });
        }
        _ => {}
    }
}

fn power_menu(hwnd: HWND) {
    let items = [
        (1, "Lock".to_string()),
        (2, "Sleep".into()),
        (0, String::new()),
        (5, "Sign out".into()),
        (3, "Restart".into()),
        (4, "Shut down".into()),
    ];
    let choice = menu::run(hwnd, &items);
    if choice != 0 {
        close();
    }
    match choice {
        1 => command("lock"),
        2 => command("sleep"),
        3 => command("restart"),
        4 => command("shut down"),
        5 => command("sign out"),
        _ => {}
    }
}

fn key_down(hwnd: HWND, key: VIRTUAL_KEY) {
    match key {
        VK_ESCAPE => {
            let cleared = with(|m| {
                let had = !m.query.is_empty() || m.prompt.is_some();
                let scroll = m.scroll;
                let noting = matches!(m.prompt, Some(Prompt::Note(_)));
                m.query.clear();
                m.prompt = None;
                if had {
                    m.arrange();
                    m.scroll_to(if noting { scroll } else { 0 });
                }
                had
            });
            if cleared != Some(true) {
                if with(|m| m.on_adding().then(|| m.show_view(m.settings_view()))).flatten().is_some() {
                    return;
                }
                close();
            }
        }
        VK_RETURN if unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 && GetKeyState(VK_SHIFT.0 as i32) < 0 } => {
            let app = with(|m| m.rows.get(m.selected?).filter(|r| is_app(&r.key)).map(|r| r.key.clone())).flatten();
            if let Some(key) = app {
                close();
                apps::launch_as_admin(&key);
            }
        }
        VK_RETURN => open_selected(hwnd),
        VK_TAB => {
            // Tab and Shift+Tab walk through the categories.
            let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            with(|m| {
                let views: Vec<usize> = m.sidebar().iter().filter_map(|s| if let Side::View(i) = s.0 { Some(i) } else { None }).collect();
                let (n, at) = (views.len(), views.iter().position(|v| *v == m.view.min(m.settings_view())).unwrap_or(0));
                m.show_view(views[(at + if back { n - 1 } else { 1 }) % n]);
            });
        }
        VK_DOWN => drop(with(|m| m.move_selection(0, 1))),
        VK_UP => drop(with(|m| m.move_selection(0, -1))),
        VK_LEFT => drop(with(|m| m.move_selection(-1, 0))),
        VK_RIGHT => drop(with(|m| m.move_selection(1, 0))),
        _ => {}
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let moving = with(|m| m.paint(dc));
            let _ = EndPaint(hwnd, &ps);
            after_paint(hwnd, moving == Some(true));
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_ACTIVATE if wp.0 & 0xffff == 0 => close(), // clicked somewhere else
        WM_CLOSE => close(),
        // Already closing: ignore anything typed or clicked on the way out.
        WM_KEYDOWN | WM_CHAR | WM_LBUTTONUP | WM_RBUTTONUP | WM_MOUSEWHEEL if !is_open() => {}
        WM_KEYDOWN => key_down(hwnd, VIRTUAL_KEY(wp.0 as u16)),
        WM_CHAR => {
            with(|m| {
                match char::from_u32(wp.0 as u32) {
                    // Ctrl+Backspace takes the last word.
                    Some('\u{8}' | '\u{7f}') if wp.0 == 0x7f || GetKeyState(VK_CONTROL.0 as i32) < 0 => {
                        let rest = m.query.trim_end().rfind(' ').map_or(0, |i| i + 1);
                        m.query.truncate(rest);
                    }
                    Some('\u{8}') => drop(m.query.pop()),
                    Some('\u{16}') => {
                        let text = clipboard::text(hwnd).unwrap_or_default();
                        let line = text.trim().lines().next().unwrap_or("");
                        m.query.extend(line.chars().filter(|c| !c.is_control()).take(200));
                    }
                    Some(c) if !c.is_control() && m.query.chars().count() < if matches!(m.prompt, Some(Prompt::Note(_))) { 200 } else { 60 } => m.query.push(c),
                    _ => return,
                }
                if matches!(m.prompt, Some(Prompt::Note(_))) {
                    return m.redraw(); // it shows on the page
                }
                m.scroll = 0;
                m.motion.scroll = Spring::default();
                m.arrange();
            });
        }
        WM_MOUSEMOVE if wp.0 & MK_LBUTTON.0 as usize != 0 && prefs::drag(x) => {}
        WM_MOUSEMOVE => {
            with(|m| {
                // Windows also sends this when nothing moved; don't steal the
                // selection from the keyboard then.
                if m.drag.is_some() && wp.0 & MK_LBUTTON.0 as usize != 0 {
                    m.mouse = (x, y);
                    m.drag_to(x, y);
                    if m.drag.as_ref().is_some_and(|d| d.moving) {
                        m.selected = None;
                        return;
                    }
                }
                if m.mouse != (x, y) {
                    let before = (m.selected, m.side_at(m.mouse.0, m.mouse.1));
                    let spot = m.spot_at(m.mouse.0, m.mouse.1);
                    m.mouse = (x, y);
                    m.selected = m.row_at(x, y).or(m.selected.filter(|_| m.searching()));
                    if (before != (m.selected, m.side_at(x, y)) || spot != m.spot_at(x, y)) && wp.0 & MK_LBUTTON.0 as usize == 0 {
                        m.redraw();
                    }
                }
            });
        }
        WM_MOUSEWHEEL => {
            let notches = (wp.0 >> 16) as i16 as i32;
            with(|m| {
                m.scroll_to(m.scroll - notches * m.px(126) / 120);
                m.by_wheel = true;
                m.redraw();
            });
        }
        WM_LBUTTONDOWN if prefs::grab(x, y) => drop(SetCapture(hwnd)),
        WM_LBUTTONDOWN => {
            let grabbed = with(|m| {
                let row = m.row_at(x, y).and_then(|i| m.rows.get(i)).filter(|r| r.kind == Kind::Tile && m.can_drag(&r.key));
                let top = m.body().0 - m.motion.scroll.at.round() as i32;
                m.drag = row.map(|r| Drag {
                    key: r.key.clone(),
                    start: (x, y),
                    grab: (x - r.r.left, y - r.r.top - top),
                    at: (x, y),
                    moving: false,
                });
                m.drag.is_some()
            });
            if grabbed == Some(true) {
                SetCapture(hwnd);
            }
        }
        WM_CAPTURECHANGED => {
            with(|m| {
                m.drag = None;
                m.redraw();
            });
            prefs::let_go();
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            if with(|m| m.sheet.sliding.is_some()) == Some(true) {
                let _ = ReleaseCapture();
                return LRESULT(0);
            }
            // Dropped on the bar: put it there.
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            if inside(&crate::bar_place(), p.x, p.y) {
                if let Some(Some(d)) = with(|m| m.drag.take().filter(|d| d.moving)) {
                    let _ = ReleaseCapture();
                    crate::set_pinned(&apps::as_pin(&d.key), true);
                    with(|m| m.arrange());
                    return LRESULT(0);
                }
            }
            let moved = with(|m| m.drag.take().filter(|d| d.moving).map(|d| m.drop_tile(d)));
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            if moved.flatten().is_some() {
                return LRESULT(0);
            }
            let left = msg == WM_LBUTTONUP;
            let (on_row, side, spot, home) = with(|m| {
                let row = m.row_at(x, y);
                m.selected = row.or(m.selected);
                (row.is_some(), m.side_at(x, y), m.spot_at(x, y), m.on_home() && x > m.px(SIDEBAR) && y > m.body().0)
            })
            .unwrap_or_default();
            match side {
                Some(Side::Power) => power_menu(hwnd),
                Some(Side::Me) => page::page_menu(hwnd),
                Some(Side::New) => start_prompt(Prompt::NewCategory),
                Some(Side::View(i)) if left => drop(with(|m| m.show_view(i))),
                Some(Side::View(i)) => category_menu(hwnd, i),
                None if on_row && left => open_selected(hwnd),
                None if on_row => item_menu(hwnd),
                None => match spot {
                    Some(s) if left => page::click(hwnd, s),
                    Some(Spot::Note(i)) => page::note_menu(hwnd, i),
                    _ if home && !left => page::page_menu(hwnd),
                    _ if home => drop(with(|m| m.stop_typing())),
                    _ => {}
                },
            }
        }
        WM_FOUND => {
            let found = *Box::from_raw(lp.0 as *mut (String, Vec<Key>));
            with(|m| {
                if m.on_results() && m.query.trim().to_lowercase() == found.0 {
                    // Keep the line that was chosen, unless it was simply the first.
                    let chosen = m.selected.filter(|i| *i > 0).and_then(|i| m.rows.get(i)).map(|r| r.key.clone());
                    let at = m.scroll;
                    m.files = found;
                    m.arrange();
                    m.scroll_to(at);
                    if let Some(i) = chosen.and_then(|k| m.rows.iter().position(|r| r.key == k)) {
                        m.selected = Some(i);
                    }
                }
            });
        }
        WM_LOADED => {
            let done = *Box::from_raw(lp.0 as *mut Done);
            with(|m| match done {
                Done::Icon(key, size, icon) => {
                    let key = (key, size);
                    m.waiting.remove(&key);
                    // Small icons are dropped on closing, so don't keep late ones.
                    if size == m.icon_size(Kind::Tile) {
                        m.colors.insert(key.0.clone(), icon.as_ref().and_then(crate::vinyl::main_color));
                    }
                    if m.open || size == m.icon_size(Kind::Tile) {
                        m.icons.insert(key, icon);
                        m.redraw();
                    }
                }
                Done::Recent(files) => {
                    let on_files = m.query.is_empty() && m.prompt.is_none() && m.cats().get(m.view).is_some_and(|c| c.files);
                    let changed = !files.iter().map(|f| &f.0).eq(m.recent.iter().map(|f| &f.0));
                    m.recent = files;
                    if (changed && on_files) || m.on_home() {
                        m.arrange();
                    }
                }
                Done::Usage(u) => {
                    m.page.usage = u;
                    if m.on_home() {
                        m.arrange();
                    }
                }
                Done::Picture(p, icon) => {
                    match icon {
                        Some(i) => drop(m.page.pics.insert(p, i)),
                        None => drop(m.page.pics.remove(&p)),
                    }
                    m.redraw();
                }
                Done::App { .. } | Done::Opened(_) => {}
            });
        }
        WM_APPS_READY => {
            let list = *Box::from_raw(lp.0 as *mut Vec<Entry>);
            with(|m| {
                if m.categories.is_none() && !list.is_empty() {
                    m.categories = Some(categories::sort(&list));
                    m.save();
                }
                // Only rebuild when something changed, to keep the selection.
                if !list.iter().map(|e| &e.key).eq(m.apps.iter().map(|e| &e.key)) {
                    m.apps = list;
                    m.arrange();
                }
            });
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

//! The start menu's home page: greeting, record player, recent things, notes.
//! Everything here is placed in the page's own coordinates and scrolls with it.
use super::*;
use crate::{
    canvas::lerp,
    home::{self, Card, Note, Pic, Prefs, Usage},
    media::Cmd,
    panel::Playing,
    vinyl,
};
use std::cell::Cell;

/// Things that can be clicked besides tiles and lines.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Spot {
    Face,
    Hero,
    Disc,
    Previous,
    Play,
    Next,
    Player,
    Note(usize),
    NewNote,
    Set(Act),
}

use super::prefs::Act;

const HERO: i32 = 104;
const PLAYER: (i32, i32) = (340, 188);
const DISC: i32 = 156;
const NOTE: i32 = 36;

#[derive(Default)]
pub struct Page {
    pub prefs: Prefs,
    pub notes: Vec<Note>,
    pub usage: Vec<Usage>,
    pub spots: Vec<(Spot, RECT)>,
    pub glow: HashMap<Spot, Spring>,
    pub pics: HashMap<Pic, Icon>,
    pub notice: &'static str,
    struck: Vec<Spring>, // how far each note is crossed out
    song: Option<Playing>,
    label: Option<Icon>,
    disc: Option<Icon>,
    angle: f32,
    speed: Spring,
    arm: Spring,
    /// Where the record turns, and what is behind it: enough to draw the next
    /// frame without the rest of the menu.
    stage: Option<(RECT, Vec<u32>, f32)>,
    pub turning: bool,
    /// Something other than the record has to be drawn again.
    pub stale: Cell<bool>,
}

impl Page {
    pub fn load() -> Self {
        Page { prefs: Prefs::load(), notes: home::load_notes(), ..Default::default() }
    }

    /// Let go of what is quick to make again.
    pub fn rest(&mut self) {
        (self.stage, self.disc, self.label, self.turning) = (None, None, None, false);
        self.song = None;
    }
}

impl Menu {
    pub fn on_home(&self) -> bool {
        self.view == 0 && !self.searching() && self.cats().first().is_some_and(|c| !c.files)
    }

    pub fn name(&self) -> String {
        if self.page.prefs.name.is_empty() { home::first_name(&self.user) } else { self.page.prefs.name.clone() }
    }

    /// Ask for the pictures at the sizes they are shown.
    pub fn load_pictures(&mut self) {
        self.page.pics.clear();
        let inner = self.px(WIDTH - SIDEBAR - 36);
        for (p, w, h, r) in [
            (Pic::Face, self.px(64), self.px(64), self.px(32)),
            (Pic::SmallFace, self.px(30), self.px(30), self.px(15)),
            (Pic::Banner, inner, self.px(HERO), self.px(14)),
        ] {
            if home::has_picture(p) {
                let _ = self.jobs.send(Job::Picture(p, w, h, r as f32));
            }
        }
        self.redraw();
    }

    pub fn set_song(&mut self, song: Option<Playing>) {
        let size = (self.px(DISC) as f32 * vinyl::LABEL) as i32 + 2;
        let art = |s: &Option<Playing>| s.as_ref().and_then(|s| s.cover.as_ref().map(|c| std::sync::Arc::as_ptr(c) as usize));
        if self.page.label.is_none() || art(&self.page.song) != art(&song) {
            let t = self.theme.wash;
            let cover = song.as_ref().and_then(|s| s.cover.as_ref());
            self.page.label = Some(cover.map_or_else(|| vinyl::plain_label(size, (t[0], t[2])), |c| vinyl::label(c, size)));
        }
        self.page.song = song;
        self.redraw();
    }

    /// Place everything on the page.
    pub fn arrange_home(&mut self) {
        let (x0, inner) = self.columns();
        let items = self.cats()[0].items.clone();
        let shows = |m: &Menu, c| m.page.prefs.shows(c);
        let mut y = 0;
        let hero = rect(x0, y, inner, self.px(HERO));
        self.page.spots.push((Spot::Face, rect(x0 + self.px(20), y + self.px(20), self.px(64), self.px(64))));
        self.page.spots.push((Spot::Hero, hero));
        y = hero.bottom + self.px(10);
        self.heading(self.cats()[0].name.clone(), 0, &mut y);
        // A full row needs no lonely "Add file" below it; the page's menu has it too.
        let n = items.iter().filter(|k| self.name_of(k).is_some()).count();
        self.add_tiles(&items, &mut y, n == 0 || n % COLUMNS as usize != 0);

        let used: Vec<Key> = if shows(self, Card::Used) { self.most_used(&items) } else { vec![] };
        if !used.is_empty() {
            y += self.px(4);
            self.heading("Most used".into(), 0, &mut y);
            self.add_tiles(&used, &mut y, false);
        }

        // The record on the left, the way back to recent things on the right.
        let (top, mut left, mut right) = (y + self.px(12), y, y);
        let player = shows(self, Card::Player);
        let (pw, ph) = (self.px(PLAYER.0), self.px(PLAYER.1));
        if player {
            let card = rect(x0, top, pw, ph);
            let disc = rect(x0 + self.px(16), top + (ph - self.px(DISC)) / 2, self.px(DISC), self.px(DISC));
            let (bx, by, small, big) = (disc.right + self.px(20), top + self.px(108), self.px(36), self.px(44));
            let button = |x: i32, s: i32| rect(bx + x, by + (big - s) / 2, s, s);
            self.page.spots.extend([
                (Spot::Previous, button(0, small)),
                (Spot::Play, button(small + self.px(4), big)),
                (Spot::Next, button(small + big + self.px(8), small)),
                (Spot::Disc, disc),
                (Spot::Player, card),
            ]);
            left = card.bottom;
        }
        if shows(self, Card::Recent) {
            let lines = self.jump_back(&used, &items);
            if !lines.is_empty() {
                let x = if player { pw + self.px(14) } else { 0 };
                right = top - self.px(6);
                self.heading("Jump back in".into(), x, &mut right);
                let (w, h) = (inner - x, self.px(39));
                for (key, name, when) in lines {
                    self.rows.push(Row { key, name, r: rect(x0 + x, right, w, h), kind: Kind::Line, note: when });
                    right += h;
                }
            }
        }
        y = left.max(right);

        if shows(self, Card::Notes) {
            y += self.px(10);
            self.heading("Notes".into(), 0, &mut y);
            let h = self.px(NOTE);
            for i in 0..self.page.notes.len() + 1 {
                let spot = if i < self.page.notes.len() { Spot::Note(i) } else { Spot::NewNote };
                self.page.spots.push((spot, rect(x0, y + self.px(6), inner, h)));
                y += h;
            }
            y += self.px(16);
        }
        self.content = y + self.px(8);
    }

    fn heading(&mut self, label: String, x: i32, y: &mut i32) {
        self.headings.push((label, x, *y));
        *y += self.px(34);
    }

    /// One row of the apps used most that aren't favorites already.
    fn most_used(&self, favorites: &[Key]) -> Vec<Key> {
        let find = |id: &str| self.apps.iter().find(|a| a.key.get(4..).is_some_and(|k| k.to_lowercase() == id)).map(|a| a.key.clone());
        let used = self.page.usage.iter().filter_map(|u| find(&u.id));
        used.filter(|k| !favorites.contains(k)).take(COLUMNS as usize).collect()
    }

    /// Files and apps by when they were last opened: (key, name, how long ago).
    fn jump_back(&self, used: &[Key], favorites: &[Key]) -> Vec<(Key, String, String)> {
        let mut all: Vec<(u64, Key)> = self.recent.iter().take(6).map(|r| (r.1, r.0.clone())).collect();
        for u in &self.page.usage {
            let Some(last) = u.last.filter(|l| *l < 7 * 86_400) else { continue };
            // Those above are a click away already.
            let app = self.apps.iter().find(|a| a.key.get(4..).is_some_and(|k| k.to_lowercase() == u.id));
            all.extend(app.filter(|a| !used.contains(&a.key) && !favorites.contains(&a.key)).map(|a| (last, a.key.clone())));
        }
        all.sort();
        all.into_iter().filter_map(|(when, key)| Some((self.name_of(&key)?, key, when))).take(4).map(|(n, k, w)| (k, n, home::ago(w))).collect()
    }

    pub fn spot_at(&self, x: i32, y: i32) -> Option<Spot> {
        let (top, bottom) = self.body();
        if !(self.on_home() || self.on_settings()) || y < top || y >= bottom {
            return None;
        }
        self.page.spots.iter().find(|s| inside(&s.1, x, y - top + self.motion.scroll.at.round() as i32)).map(|s| s.0)
    }

    /// One frame of everything on the page.
    pub fn advance_page(&mut self, hot: Option<Spot>) {
        let f = &mut self.motion.frames;
        let p = &mut self.page;
        for (s, _) in &p.spots {
            f.fade(p.glow.entry(*s).or_default(), hot == Some(*s), anim::QUICK);
        }
        let first = p.struck.len() > p.notes.len() || p.struck.is_empty();
        let from = p.struck.len();
        p.struck.resize(p.notes.len(), Spring::default());
        for (i, (v, n)) in p.struck.iter_mut().zip(&p.notes).enumerate() {
            if first || i >= from {
                *v = Spring::new(n.done as u8 as f32);
            }
            f.fade(v, n.done, anim::NORMAL);
        }
    }

    /// Turn the record. Returns true while it is moving.
    pub fn turn(&mut self) -> bool {
        let on = self.open && self.page.song.as_ref().is_some_and(|s| s.playing) && anim::ON.load(std::sync::atomic::Ordering::Relaxed);
        let playing = self.page.song.as_ref().is_some_and(|s| s.playing);
        let f = &mut self.motion.frames;
        let p = &mut self.page;
        let others = std::mem::take(&mut f.moving);
        f.ease(&mut p.speed, if on { vinyl::SPEED } else { 0.0 }, 0.7, 0.5);
        f.ease(&mut p.arm, playing as u8 as f32, anim::SLOW, 0.002);
        p.angle = (p.angle + p.speed.at * f.dt()) % 360.0;
        let moving = f.moving || p.speed.at > 0.0;
        f.moving = others;
        moving
    }

    /// The record and its arm, over whatever is there already.
    fn paint_disc(&self, c: &mut Canvas, r: RECT) {
        let p = &self.page;
        let size = (r.right - r.left) as f32;
        let (cx, cy, half) = (r.left as f32 + size / 2.0, r.top as f32 + size / 2.0, size / 2.0);
        if let Some(d) = &p.disc {
            c.icon(d, r);
        }
        if let Some(l) = &p.label {
            c.turned(l, (cx, cy), half * vinyl::LABEL, p.angle);
        }
        let hole = self.px(3) as f32;
        c.fade_at([cx - hole, cy - hole, cx + hole, cy + hole], hole, (0xE8E8EE, 0x9A9AA4), 1.0);

        // The arm rests beside the record and swings in to play.
        let (px, py) = (r.right as f32 + self.px(5) as f32, r.top as f32 + self.px(12) as f32);
        let (sin, cos) = (19.0 * p.arm.at).to_radians().sin_cos();
        let at = |along: f32| (px - along * sin, py + along * cos);
        let (bend, end) = (at(half * 0.98), at(half * 1.18));
        let (thin, thick) = (self.px(3) as f32, self.px(7) as f32);
        for (dx, rgb, k) in [(1.5, 0x000000, 0.35), (0.0, 0xD9D9E0, 1.0)] {
            let s = |p: (f32, f32)| (p.0 + dx, p.1 + dx);
            c.line(s((px, py)), s(bend), thin, rgb, k);
            c.line(s(bend), s(end), thick, rgb, k);
        }
        let base = self.px(8) as f32;
        c.fade_at([px - base, py - base, px + base, py + base], base, (0xF2F2F6, 0x8E8E98), 1.0);
    }

    /// Draw only the record. False if the whole menu has to be drawn instead.
    pub fn paint_turn(&mut self, dc: HDC) -> bool {
        if self.page.stale.get() || !self.page.turning || self.drag.is_some() || self.page.stage.is_none() || self.canvas.is_none() {
            return false;
        }
        let (Some(mut c), Some((area, behind, shift))) = (self.canvas.take(), self.page.stage.take()) else { return false };
        self.motion.frames.begin();
        self.page.turning = self.turn();
        self.motion.frames.moving = self.page.turning;
        self.motion.frames.end();
        c.opacity = 1.0;
        c.put_back(area, &behind);
        let (top, bottom) = self.body();
        c.clip(top, bottom);
        c.shift = (0.0, shift);
        if let Some(r) = self.disc_place() {
            self.paint_disc(&mut c, r);
        }
        c.clip(0, c.h);
        c.shift = (0.0, 0.0);
        c.show(dc);
        self.canvas = Some(c);
        self.page.stage = Some((area, behind, shift));
        true
    }

    fn disc_place(&self) -> Option<RECT> {
        self.page.spots.iter().find(|s| s.0 == Spot::Disc).map(|s| s.1)
    }

    /// The part of the window that changes while the record turns.
    pub fn turning_part(&self) -> Option<RECT> {
        self.page.stage.as_ref().filter(|_| self.page.turning).map(|s| s.0)
    }

    pub fn paint_page(&mut self, c: &mut Canvas) {
        let t = self.theme;
        let [text, small, heading, glyph, bold] = self.fonts;
        let shift = c.shift.1;
        let glow = |s: Spot| self.page.glow.get(&s).map_or(0.0, |g| g.at);
        let full = c.opacity;
        let spots = self.page.spots.clone();
        let place = |s: Spot| spots.iter().find(|p| p.0 == s).map(|p| p.1);

        if let (Some(r), Some(face)) = (place(Spot::Hero), place(Spot::Face)) {
            let radius = self.px(14) as f32;
            let banner = self.page.pics.get(&Pic::Banner);
            match banner {
                Some(b) => c.icon(b, r),
                None => {
                    c.fade(r, radius, (t.wash[0], t.wash[2]), 0.42);
                    c.round(r, radius, t.fg, 0.04);
                }
            }
            let on = glow(Spot::Hero).max(glow(Spot::Face));
            c.round(r, radius, 0xFFFFFF, 0.05 * on);
            match self.page.pics.get(&Pic::Face) {
                Some(f) => c.icon(f, face),
                None => {
                    c.fade(face, self.px(32) as f32, (lerp(t.wash[0], 0xFFFFFF, 0.2), lerp(t.wash[2], 0xFFFFFF, 0.1)), 1.0);
                    let initial: String = self.name().chars().take(1).flat_map(char::to_uppercase).collect();
                    c.text(heading, &initial, face, 0xFFFFFF, DT_CENTER);
                }
            }
            c.round(face, self.px(32) as f32, 0x000000, 0.45 * glow(Spot::Face));
            c.opacity = full * glow(Spot::Face);
            c.text(glyph, "\u{E722}", face, 0xFFFFFF, DT_CENTER);
            c.opacity = full * glow(Spot::Hero);
            let edit = rect(r.right - self.px(44), r.top + self.px(8), self.px(36), self.px(36));
            c.text(glyph, "\u{E70F}", edit, 0xFFFFFF, DT_CENTER);
            c.opacity = full;
            let (fg, dim) = if banner.is_some() { (0xFFFFFF, 0xDCDCE2) } else { (t.fg, lerp(t.dim, t.fg, 0.4)) };
            let x = face.right + self.px(18);
            let room = r.right - self.px(48) - x;
            c.text(heading, &format!("{}, {}", home::greeting(), self.name()), rect(x, r.top + self.px(22), room, self.px(34)), fg, DT_LEFT);
            let under = if self.page.notice.is_empty() { crate::long_date() } else { self.page.notice.into() };
            c.text(text, &under, rect(x, r.top + self.px(56), room, self.px(22)), dim, DT_LEFT);
        }

        if let Some(r) = place(Spot::Player) {
            c.round(r, self.px(14) as f32, t.fg, 0.06 + 0.03 * glow(Spot::Player));
            let song = self.page.song.as_ref();
            let play = place(Spot::Play).unwrap_or(r);
            let x = play.left - self.px(40);
            let room = r.right - self.px(12) - x;
            let (title, under) = song.map_or(("Nothing playing", "Open your player"), |s| (s.title.as_str(), s.artist.as_str()));
            c.text(bold, title, rect(x, r.top + self.px(44), room, self.px(24)), t.fg, DT_LEFT);
            c.text(small, under, rect(x, r.top + self.px(68), room, self.px(20)), t.dim, DT_LEFT);
            if let Some(s) = song {
                for (spot, code) in [(Spot::Previous, "\u{E892}"), (Spot::Next, "\u{E893}")] {
                    if let Some(b) = place(spot) {
                        c.round(b, self.px(18) as f32, t.fg, 0.14 * glow(spot));
                        c.text(glyph, code, b, t.fg, DT_CENTER);
                    }
                }
                let light = |rgb| lerp(rgb, 0xFFFFFF, 0.12 + 0.14 * glow(Spot::Play));
                c.fade(play, self.px(22) as f32, (light(t.wash[0]), light(t.wash[2])), 0.95);
                c.text(glyph, if s.playing { "\u{E769}" } else { "\u{E768}" }, play, 0xFFFFFF, DT_CENTER);
            }
        }

        // Notes
        let (first, last) = (self.page.spots.iter().find(|s| matches!(s.0, Spot::Note(_) | Spot::NewNote)), place(Spot::NewNote));
        if let (Some((_, a)), Some(b)) = (first, last) {
            let gap = self.px(6);
            let card = rect(a.left, a.top - gap, a.right - a.left, b.bottom - a.top + gap * 2);
            c.round(card, self.px(14) as f32, t.fg, 0.06);
        }
        let typing = match self.prompt {
            Some(Prompt::Note(i)) => Some(i.map_or(Spot::NewNote, Spot::Note)),
            _ => None,
        };
        for (spot, r) in spots.iter().filter(|s| matches!(s.0, Spot::Note(_) | Spot::NewNote)) {
            if r.bottom as f32 + shift < 0.0 || r.top as f32 + shift > c.h as f32 {
                continue;
            }
            let row = rect(r.left + self.px(6), r.top, r.right - r.left - self.px(12), r.bottom - r.top);
            let active = typing == Some(*spot);
            c.round(row, self.px(9) as f32, t.fg, 0.10 * glow(*spot).max(active as u8 as f32 * 0.8));
            let (s, h) = (self.px(20), r.bottom - r.top);
            let mark = rect(r.left + self.px(18), r.top + (h - s) / 2, s, s);
            let x = mark.right + self.px(12);
            let line = rect(x, r.top, r.right - self.px(16) - x, h);
            let note = match spot {
                Spot::Note(i) => self.page.notes.get(*i),
                _ => None,
            };
            if let (Some(n), Spot::Note(i)) = (note, spot) {
                let done = self.page.struck.get(*i).map_or(0.0, |s| s.at);
                c.round(mark, s as f32 / 2.0, t.fg, 0.16);
                c.fade(mark, s as f32 / 2.0, (lerp(t.wash[0], 0xFFFFFF, 0.12), lerp(t.wash[2], 0xFFFFFF, 0.12)), 0.95 * done);
                c.opacity = full * done;
                c.text(small, "\u{2713}", mark, 0xFFFFFF, DT_CENTER);
                c.opacity = full;
                if !active {
                    c.opacity = full * (1.0 - 0.5 * done);
                    c.text(text, &n.text, line, t.fg, DT_LEFT);
                    let w = c.text_width(text, &n.text).min(line.right - line.left) as f32 * done;
                    if w > 1.0 {
                        let y = (r.top + r.bottom) as f32 / 2.0 + self.px(1) as f32;
                        c.line((x as f32, y), (x as f32 + w, y), self.px(1).max(1) as f32 * 1.3, t.fg, 0.9);
                    }
                    c.opacity = full;
                }
            } else {
                c.text(glyph, "\u{E710}", mark, t.dim, DT_CENTER);
                if !active {
                    c.text(text, "Add a note", line, t.dim, DT_LEFT);
                }
            }
            if active {
                if self.query.is_empty() {
                    c.text(text, "Type it, then press Enter", rect(x + self.px(3), r.top, line.right - x, h), t.dim, DT_LEFT);
                }
                // Show the end of what is typed if it doesn't fit.
                let (mut from, room) = (0, line.right - line.left - self.px(4));
                while c.text_width(text, &self.query[from..]) > room {
                    from += self.query[from..].chars().next().map_or(1, char::len_utf8);
                }
                c.text(text, &self.query[from..], line, t.fg, DT_LEFT);
                let caret = x + c.text_width(text, &self.query[from..]);
                c.round(rect(caret, r.top + (h - self.px(16)) / 2, self.px(1).max(1), self.px(16)), 0.0, t.fg, 0.9);
            }
        }

        // The record comes last, so it can turn on its own from here.
        self.page.stage = None;
        if let Some(r) = self.disc_place() {
            let size = r.right - r.left;
            if self.page.disc.as_ref().is_none_or(|d| d.w != size) {
                self.page.disc = Some(vinyl::disc(size, (lerp(t.wash[0], 0xFFFFFF, 0.4), lerp(t.wash[2], 0xFFFFFF, 0.4))));
            }
            let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
            c.glow((cx, cy + self.px(6) as f32), size as f32 * 0.60, 0x000000, 0.75);
            let y = shift.round() as i32;
            let area = RECT {
                left: r.left.max(0),
                top: (r.top + y - self.px(4)).clamp(0, c.h),
                right: (r.right + self.px(20)).min(c.w),
                bottom: (r.bottom + y + self.px(4)).clamp(0, c.h),
            };
            if area.bottom > area.top {
                self.page.stage = Some((area, c.copy(area), shift));
            }
            self.paint_disc(c, r);
        }
    }
}

/// The song changed, started or stopped.
pub fn update_song() {
    if is_open() {
        let song = crate::song();
        with(|m| m.set_song(song));
    }
}

pub fn click(hwnd: HWND, spot: Spot) {
    let has_song = with(|m| m.page.song.is_some()) == Some(true);
    match spot {
        Spot::Face | Spot::Hero => page_menu(hwnd),
        Spot::Previous if has_song => crate::player(Cmd::Previous),
        Spot::Next if has_song => crate::player(Cmd::Next),
        Spot::Play | Spot::Disc if has_song => crate::player(Cmd::Toggle),
        Spot::Player | Spot::Previous | Spot::Next | Spot::Play | Spot::Disc => {
            close();
            crate::open_player();
        }
        Spot::Note(i) => drop(with(|m| {
            m.stop_typing();
            if let Some(n) = m.page.notes.get_mut(i) {
                n.done = !n.done;
            }
            home::save_notes(&m.page.notes);
            m.redraw();
        })),
        Spot::NewNote => drop(with(|m| m.type_note(None))),
        Spot::Set(a) => prefs::click(hwnd, a),
    }
}

impl Menu {
    pub fn type_note(&mut self, i: Option<usize>) {
        if i.is_none() && self.page.notes.len() >= home::MOST_NOTES {
            return;
        }
        self.query = i.and_then(|i| self.page.notes.get(i)).map(|n| n.text.clone()).unwrap_or_default();
        self.prompt = Some(Prompt::Note(i));
        self.arrange();
        self.show_note(i.map_or(Spot::NewNote, Spot::Note));
    }

    /// Scroll until a note can be seen.
    fn show_note(&mut self, spot: Spot) {
        let (top, bottom) = self.body();
        if let Some(r) = self.page.spots.iter().find(|s| s.0 == spot).map(|s| s.1) {
            if r.bottom + self.px(14) > self.scroll + bottom - top {
                self.scroll_to(r.bottom + self.px(14) - (bottom - top));
            }
        }
        self.by_wheel = false;
    }

    pub fn stop_typing(&mut self) {
        if matches!(self.prompt, Some(Prompt::Note(_))) {
            self.prompt = None;
            self.query.clear();
            self.redraw();
        }
    }

    /// Enter was pressed in a note. A new one leaves room for the next.
    pub fn finish_note(&mut self, i: Option<usize>) {
        let typed = self.query.trim().to_string();
        match i {
            Some(i) if typed.is_empty() => drop((i < self.page.notes.len()).then(|| self.page.notes.remove(i))),
            Some(i) => self.page.notes.get_mut(i).into_iter().for_each(|n| n.text = typed.clone()),
            None if typed.is_empty() => {}
            None => self.page.notes.push(Note { text: typed.clone(), done: false }),
        }
        home::save_notes(&self.page.notes);
        self.stop_typing();
        self.arrange();
        if i.is_none() && !typed.is_empty() {
            self.type_note(None);
        }
    }
}

pub fn add_note(text: &str) {
    with(|m| {
        if m.page.notes.len() < home::MOST_NOTES {
            m.page.notes.push(Note { text: text.into(), done: false });
            home::save_notes(&m.page.notes);
        }
    });
}

pub fn note_menu(hwnd: HWND, i: usize) {
    let items = [(1, "Edit".to_string()), (2, "Remove".into()), (0, String::new()), (3, "Remove the ticked ones".into())];
    match menu::run(hwnd, &items) {
        1 => drop(with(|m| m.type_note(Some(i)))),
        n @ (2 | 3) => drop(with(|m| {
            m.stop_typing();
            if n == 3 {
                m.page.notes.retain(|n| !n.done);
            } else if i < m.page.notes.len() {
                m.page.notes.remove(i);
            }
            home::save_notes(&m.page.notes);
            m.arrange();
        })),
        _ => {}
    }
}

/// Your pictures and name, and what the page shows.
pub fn page_menu(hwnd: HWND) {
    let Some(shown) = with(|m| home::CARDS.map(|c| m.page.prefs.shows(c.0))) else { return };
    let mut items = vec![(1, "Change profile picture...".to_string()), (2, "Change banner...".into()), (3, "Change name...".into()), (6, "Add file to this page...".into())];
    for (id, p, label) in [(4, Pic::Face, "Remove profile picture"), (5, Pic::Banner, "Remove banner")] {
        if home::has_picture(p) {
            items.push((id, label.into()));
        }
    }
    items.push((0, String::new()));
    items.extend(home::CARDS.iter().enumerate().map(|(i, c)| (10 + i, tick(shown[i], c.1))));
    match menu::run(hwnd, &items) {
        0 => {}
        1 => change_picture(Pic::Face),
        2 => change_picture(Pic::Banner),
        3 => start_prompt(Prompt::Name),
        6 => add_file(hwnd),
        n @ (4 | 5) => {
            home::remove_picture(if n == 4 { Pic::Face } else { Pic::Banner });
            with(|m| m.load_pictures());
        }
        id => drop(with(|m| {
            let card = home::CARDS[id - 10].0;
            if m.page.prefs.shows(card) {
                m.page.prefs.hidden.push(card);
            } else {
                m.page.prefs.hidden.retain(|c| *c != card);
            }
            m.page.prefs.save();
            m.stop_typing();
            m.arrange();
        })),
    }
}

fn change_picture(p: Pic) {
    let Some((dpi, on_top)) = with(|m| (m.dpi, m.on_top)) else { return };
    close();
    let picked = apps::pick_picture();
    let bad = picked.is_some_and(|path| !home::set_picture(p, &path));
    if !is_open() {
        toggle(dpi, on_top);
    }
    with(|m| {
        m.page.notice = if bad { "Couldn't open that. Try a PNG or JPG." } else { "" };
        m.load_pictures();
    });
}

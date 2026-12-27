//! A tiny software canvas with real transparency: smooth shapes, text, icons.
//! Pixels are premultiplied ARGB, which is what Windows expects for glass.
use std::collections::HashMap;

use windows::{
    core::PCWSTR,
    Win32::{Foundation::*, Graphics::Gdi::*},
};

use crate::{apps::Icon, theme::Theme};

/// A 32-bit bitmap we can both draw on with GDI and edit directly.
pub struct Dib {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    px: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Dib {
    pub fn new(w: i32, h: i32) -> Option<Self> {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut px, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bmp.into());
            Some(Dib { dc, bmp, old, px: px as _, w, h })
        }
    }
    pub fn pixels(&mut self) -> &mut [u32] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.px, (self.w * self.h) as usize)
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

pub fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub fn make_font(name: PCWSTR, px: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(-px, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, name)
    }
}

/// Paint `rgb` over a premultiplied pixel. `a` is 0..=256.
/// Works on two channels at a time, which is what keeps frames cheap.
#[inline(always)]
fn over(p: &mut u32, rgb: u32, a: u32) {
    const M: u32 = 0x00ff_00ff;
    let (src, keep) = (rgb | 0xff00_0000, 256 - a);
    let rb = ((*p & M) * keep + (src & M) * a) >> 8 & M;
    let ag = ((*p >> 8 & M) * keep + (src >> 8 & M) * a) & !M;
    *p = ag | rb;
}

/// Multiply all four channels. `k` is 0..=256.
#[inline(always)]
fn scale(p: u32, k: u32) -> u32 {
    const M: u32 = 0x00ff_00ff;
    ((p & M) * k >> 8 & M) | ((p >> 8 & M) * k & !M)
}

/// The colour between pixels, so resizing looks smooth.
fn sample(i: &Icon, x: f32, y: f32) -> u32 {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let get = |dx: i32, dy: i32| {
        let (x, y) = (x0 as i32 + dx, y0 as i32 + dy);
        if x < 0 || y < 0 || x >= i.w || y >= i.h { 0 } else { i.px[(y * i.w + x) as usize] }
    };
    let part = [(get(0, 0), (1.0 - fx) * (1.0 - fy)), (get(1, 0), fx * (1.0 - fy)), (get(0, 1), (1.0 - fx) * fy), (get(1, 1), fx * fy)];
    let m = |s: u32| (part.iter().map(|(p, k)| (p >> s & 255) as f32 * k).sum::<f32>() as u32).min(255);
    m(24) << 24 | m(16) << 16 | m(8) << 8 | m(0)
}

pub fn lerp(a: u32, b: u32, t: f32) -> u32 {
    let m = |s: u32| ((a >> s & 255) as f32 * (1.0 - t) + (b >> s & 255) as f32 * t) as u32 & 255;
    m(16) << 16 | m(8) << 8 | m(0)
}

fn backdrop(t: &Theme, w: i32, h: i32) -> Vec<u32> {
    let k = t.tint as f32 / 255.0;
    let base = if t.glass {
        [255.0 * k, (t.bg >> 16 & 255) as f32 * k, (t.bg >> 8 & 255) as f32 * k, (t.bg & 255) as f32 * k]
    } else {
        [255.0, (t.bg >> 16 & 255) as f32, (t.bg >> 8 & 255) as f32, (t.bg & 255) as f32] };
    let (fw, fh) = (w as f32, h as f32);
    let is_menu = h > 200;
    let mut seed = 0x9E37_79B9u32;
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / fw, y as f32 / fh);
            let mut p = base;
            let mut add = |rgb: u32, a: f32| {
                let src = [255.0, (rgb >> 16 & 255) as f32, (rgb >> 8 & 255) as f32, (rgb & 255) as f32];
                for i in 0..4 {
                    p[i] = p[i] * (1.0 - a) + src[i] * a;
                }
            };
            if is_menu {
                let k = v * fh / fw;
                for (rgb, cx, cy, size, a) in [
                    (t.wash[0], 0.05, 0.0, 0.62, 0.42),
                    (t.wash[1], 1.0, 0.12, 0.60, 0.34),
                    (t.wash[2], 0.62, fh / fw + 0.08, 0.55, 0.36),
                ] {
                    let d = ((u - cx).powi(2) + (k - cy).powi(2)).sqrt() / size;
                    let f = (1.0 - d).max(0.0);
                    add(rgb, f * f * (3.0 - 2.0 * f) * a * t.strength);
                }
            } else {
                let rgb = if u < 0.5 { lerp(t.wash[0], t.wash[1], u * 2.0) } else { lerp(t.wash[1], t.wash[2], u * 2.0 - 1.0) };
                add(rgb, (0.30 - 0.10 * v) * t.strength);
            }
            // A touch of noise hides the steps in such soft colours.
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let n = (seed & 255) as f32 / 256.0;
            let a = (p[0] + n) as u32;
            let c = |i: usize| ((p[i] + n) as u32).min(a).min(255);
            out.push(a.min(255) << 24 | c(1) << 16 | c(2) << 8 | c(3));
        }
    }
    out
}

/// The finished background: for which theme and panel, and its pixels.
pub type Backdrop = (Theme, Panel, Vec<u32>);

/// A shaded strip down the left side: width, colour, strength.
pub type Panel = Option<(i32, u32, f32)>;

/// Font, alignment, width, height, words.
type TextKey = (isize, u32, i32, i32, String);

/// How much ink each pixel of some text has, cut to where there is any.
struct Mask {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    ink: Vec<u8>,
}

pub struct Canvas {
    pub main: Dib,
    ink: Dib, // text is drawn here first, to work out its transparency
    clip: (i32, i32),
    /// Everything drawn is multiplied by this, 0.0..=1.0.
    pub opacity: f32,
    /// Everything drawn is moved by this much; parts of a pixel count too.
    pub shift: (f32, f32),
    backdrop: Option<Backdrop>, // worked out once, then reused
    words: HashMap<TextKey, Mask>, // text that has been drawn before
    widths: HashMap<(isize, String), i32>,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    pub fn new(w: i32, h: i32, saved: Option<Backdrop>) -> Option<Self> {
        let main = Dib::new(w, h)?;
        let ink = Dib::new(w, h.min(128))?;
        unsafe {
            SetBkMode(ink.dc, TRANSPARENT);
            SetTextColor(ink.dc, COLORREF(0xffffff));
        }
        Some(Canvas { w: main.w, h: main.h, clip: (0, main.h), opacity: 1.0, shift: (0.0, 0.0), backdrop: saved, words: HashMap::new(), widths: HashMap::new(), main, ink })
    }

    /// Only rows `top..bottom` can be drawn on until the next call.
    pub fn clip(&mut self, top: i32, bottom: i32) {
        self.clip = (top.max(0), bottom.min(self.h));
    }

    /// Clear to glass with the theme's colours glowing through it: side to side
    /// on the bar, as soft pools of light on the (taller) start menu.
    pub fn glass(&mut self, t: &Theme, panel: Panel) {
        self.clip = (0, self.h);
        let size = (self.w * self.h) as usize;
        if self.backdrop.as_ref().is_none_or(|b| b.0 != *t || b.1 != panel || b.2.len() != size) {
            let mut px = backdrop(t, self.w, self.h);
            if let Some((width, rgb, alpha)) = panel {
                for row in px.chunks_exact_mut(self.w as usize) {
                    row[..width as usize].iter_mut().for_each(|p| over(p, rgb, (alpha * 256.0) as u32));
                }
            }
            self.backdrop = Some((*t, panel, px));
        }
        if let Some((_, _, px)) = &self.backdrop {
            let k = (self.opacity * 256.0) as u32;
            if k < 256 && t.glass {
                self.main.pixels().iter_mut().zip(px).for_each(|(to, from)| *to = scale(*from, k));
            } else {
                self.main.pixels().copy_from_slice(px);
            }
        }
    }

    /// Hand back the background, to skip working it out next time.
    pub fn into_backdrop(mut self) -> Option<Backdrop> {
        self.backdrop.take()
    }

    /// Anti-aliased rounded rectangle. `alpha` is 0.0..=1.0.
    pub fn round(&mut self, r: RECT, radius: f32, rgb: u32, alpha: f32) {
        self.fade(r, radius, (rgb, rgb), alpha);
    }

    /// The same, blending from one colour (top left) to another (bottom right).
    pub fn fade(&mut self, r: RECT, radius: f32, colors: (u32, u32), alpha: f32) {
        self.fade_at([r.left, r.top, r.right, r.bottom].map(|v| v as f32), radius, colors, alpha);
    }

    /// The same, with edges (left, top, right, bottom) that can sit between pixels.
    pub fn fade_at(&mut self, [l, t, r, b]: [f32; 4], radius: f32, (from, to): (u32, u32), alpha: f32) {
        let alpha = alpha * self.opacity;
        if alpha <= 0.0 || r <= l || b <= t {
            return;
        }
        let (sx, sy) = self.shift;
        let (l, t, r, b) = (l + sx, t + sy, r + sx, b + sy);
        let (w, (top, bottom)) = (self.w, self.clip);
        let px = self.main.pixels();
        let (cx, cy) = ((l + r) / 2.0, (t + b) / 2.0);
        let radius = radius.min((r - l).min(b - t) / 2.0);
        let (hw, hh) = ((r - l) / 2.0 - radius, (b - t) / 2.0 - radius);
        let span = (r - l + b - t).max(1.0);
        // The colour only depends on how far along the diagonal a pixel is.
        let shades: Vec<u32> = if from == to { vec![] } else { (0..=span as i32 + 2).map(|i| lerp(from, to, (i as f32 / span).min(1.0))).collect() };
        let (x0, x1) = ((l.floor() as i32).max(0), (r.ceil() as i32).min(w));
        if x0 >= x1 {
            return;
        }
        // Between these, only the row decides how solid a pixel is.
        let m0 = ((cx - hw - 0.5).ceil() as i32).clamp(x0, x1);
        let m1 = ((cx + hw - 0.5).floor() as i32 + 1).clamp(m0, x1);
        for y in (t.floor() as i32).max(top)..(b.ceil() as i32).min(bottom) {
            let dy = ((y as f32 + 0.5 - cy).abs() - hh).max(0.0);
            let solid = |dx: f32| ((radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0) * alpha * 256.0) as u32;
            let along = (y as f32 - t).max(0.0) as i32 - l.floor() as i32;
            let shade = |x: i32| if from == to { from } else { shades[((x + along).max(0) as usize).min(shades.len() - 1)] };
            let row = &mut px[(y * w) as usize..((y + 1) * w) as usize];
            for x in (x0..m0).chain(m1..x1) {
                over(&mut row[x as usize], shade(x), solid(((x as f32 + 0.5 - cx).abs() - hw).max(0.0)));
            }
            let (a, middle) = (solid(0.0), &mut row[m0 as usize..m1 as usize]);
            if a == 0 {
                continue;
            }
            if from == to {
                middle.iter_mut().for_each(|p| over(p, from, a));
            } else {
                let first = ((m0 + along).max(0) as usize).min(shades.len() - 1);
                middle.iter_mut().zip(shades[first..].iter().chain(std::iter::repeat(&to))).for_each(|(p, c)| over(p, *c, a));
            }
        }
    }

    pub fn text_width(&mut self, font: HFONT, s: &str) -> i32 {
        if s.is_empty() {
            return 0;
        }
        let key = (font.0 as isize, s.to_string());
        if let Some(w) = self.widths.get(&key) {
            return *w;
        }
        let mut size = SIZE::default();
        unsafe {
            SelectObject(self.ink.dc, font.into());
            let w: Vec<u16> = s.encode_utf16().collect();
            let _ = GetTextExtentPoint32W(self.ink.dc, &w, &mut size);
        }
        if self.widths.len() > 300 {
            self.widths.clear();
        }
        self.widths.insert(key, size.cx);
        size.cx
    }

    /// Have Windows draw some text, white on black, and keep the result.
    fn draw_words(&mut self, font: HFONT, s: &str, iw: i32, ih: i32, align: DRAW_TEXT_FORMAT) -> Mask {
        let stride = self.ink.w;
        for row in self.ink.pixels().chunks_exact_mut(stride as usize).take(ih as usize) {
            row[..iw as usize].fill(0);
        }
        unsafe {
            SelectObject(self.ink.dc, font.into());
            let mut w: Vec<u16> = s.encode_utf16().collect();
            DrawTextW(self.ink.dc, &mut w, &mut rect(0, 0, iw, ih), align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
        }
        let ink = self.ink.pixels();
        let at = |x: i32, y: i32| (ink[(y * stride + x) as usize] >> 8) as u8;
        let (mut x0, mut y0, mut x1, mut y1) = (iw, ih, 0, 0);
        for y in 0..ih {
            for x in 0..iw {
                if at(x, y) != 0 {
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
                }
            }
        }
        let (w, h) = ((x1 - x0).max(0), (y1 - y0).max(0));
        let ink = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| at(x0 + x, y0 + y)).collect();
        Mask { x: x0, y: y0, w, h, ink }
    }

    /// One line of text, centred vertically, with "..." if it doesn't fit.
    pub fn text(&mut self, font: HFONT, s: &str, r: RECT, rgb: u32, align: DRAW_TEXT_FORMAT) {
        if s.is_empty() {
            return; // the system call below can't take it
        }
        let (iw, ih) = ((r.right - r.left).min(self.ink.w), (r.bottom - r.top).min(self.ink.h));
        // Whole pixels are moved; what's left over is blended between neighbours.
        let (sx, sy) = self.shift;
        let (bx, by) = (sx.floor(), sy.floor());
        let (fx, fy) = (((sx - bx) * 256.0) as u32, ((sy - by) * 256.0) as u32);
        let (left, up) = (r.left + bx as i32, r.top + by as i32);
        if iw <= 0 || ih <= 0 || up + ih + 1 <= self.clip.0 || up >= self.clip.1 {
            return;
        }
        let key = (font.0 as isize, align.0, iw, ih, s.to_string());
        if !self.words.contains_key(&key) {
            if self.words.len() > 300 {
                self.words.clear();
            }
            let mask = self.draw_words(font, s, iw, ih, align);
            self.words.insert(key.clone(), mask);
        }
        let m = &self.words[&key];
        let (left, up) = (left + m.x, up + m.y);
        let strength = (self.opacity * 256.0) as u32;
        let (w, (top, bottom)) = (self.w, self.clip);
        let px = self.main.pixels();
        let exact = fx == 0 && fy == 0;
        let get = |x: i32, y: i32| if x < 0 || y < 0 || x >= m.w || y >= m.h { 0 } else { m.ink[(y * m.w + x) as usize] as u32 };
        for y in 0..m.h + !exact as i32 {
            let ty = up + y;
            if ty < top || ty >= bottom {
                continue;
            }
            for x in 0..m.w + !exact as i32 {
                let a = if exact {
                    get(x, y)
                } else {
                    let row = |y: i32| get(x, y) * (256 - fx) + get(x - 1, y) * fx;
                    (row(y) * (256 - fy) + row(y - 1) * fy) >> 16
                };
                let tx = left + x;
                if a != 0 && tx >= 0 && tx < w {
                    over(&mut px[(ty * w + tx) as usize], rgb, ((a + (a >> 7)) * strength) >> 8);
                }
            }
        }
    }

    /// A soft pool of light.
    pub fn glow(&mut self, (cx, cy): (f32, f32), radius: f32, rgb: u32, alpha: f32) {
        let (cx, cy, k) = (cx + self.shift.0, cy + self.shift.1, alpha * self.opacity * 256.0);
        let (w, (top, bottom)) = (self.w, self.clip);
        if k < 1.0 {
            return;
        }
        let px = self.main.pixels();
        for y in ((cy - radius) as i32).max(top)..((cy + radius) as i32 + 1).min(bottom) {
            let dy = (y as f32 + 0.5 - cy) / radius;
            for x in ((cx - radius) as i32).max(0)..((cx + radius) as i32 + 1).min(w) {
                let dx = (x as f32 + 0.5 - cx) / radius;
                let f = (1.0 - dx * dx - dy * dy).max(0.0);
                let a = (f * f * k) as u32;
                if a > 0 {
                    over(&mut px[(y * w + x) as usize], rgb, a);
                }
            }
        }
    }

    /// A straight line with round ends.
    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), thick: f32, rgb: u32, alpha: f32) {
        let (sx, sy) = self.shift;
        let (a, b) = ((a.0 + sx, a.1 + sy), (b.0 + sx, b.1 + sy));
        let (dx, dy, r) = (b.0 - a.0, b.1 - a.1, thick / 2.0);
        let (long, k) = ((dx * dx + dy * dy).max(0.0001), alpha * self.opacity * 256.0);
        let (w, (top, bottom)) = (self.w, self.clip);
        let px = self.main.pixels();
        for y in ((a.1.min(b.1) - r - 1.0) as i32).max(top)..((a.1.max(b.1) + r + 2.0) as i32).min(bottom) {
            for x in ((a.0.min(b.0) - r - 1.0) as i32).max(0)..((a.0.max(b.0) + r + 2.0) as i32).min(w) {
                let (x0, y0) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                let t = ((x0 * dx + y0 * dy) / long).clamp(0.0, 1.0);
                let d = ((x0 - t * dx).powi(2) + (y0 - t * dy).powi(2)).sqrt();
                let cover = ((r + 0.5 - d).clamp(0.0, 1.0) * k) as u32;
                if cover > 0 {
                    over(&mut px[(y * w + x) as usize], rgb, cover);
                }
            }
        }
    }

    /// A round picture, turned by `angle` degrees.
    pub fn turned(&mut self, icon: &Icon, (cx, cy): (f32, f32), radius: f32, angle: f32) {
        let (cx, cy, k) = (cx + self.shift.0, cy + self.shift.1, self.opacity * 256.0);
        let (sin, cos) = angle.to_radians().sin_cos();
        let zoom = icon.w as f32 / (radius * 2.0);
        let (w, (top, bottom), half) = (self.w, self.clip, icon.w as f32 / 2.0 - 0.5);
        let px = self.main.pixels();
        for y in ((cy - radius) as i32).max(top)..((cy + radius) as i32 + 1).min(bottom) {
            for x in ((cx - radius) as i32).max(0)..((cx + radius) as i32 + 1).min(w) {
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                let cover = (radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                if cover == 0.0 {
                    continue;
                }
                let most = icon.w as f32 - 1.001;
                let (u, v) = ((dx * cos + dy * sin) * zoom + half, (dy * cos - dx * sin) * zoom + half);
                let s = sample(icon, u.clamp(0.0, most), v.clamp(0.0, most));
                over(&mut px[(y * w + x) as usize], s & 0xFF_FFFF, (cover * k) as u32);
            }
        }
    }

    /// Remember part of the picture, to put it back later.
    pub fn copy(&mut self, r: RECT) -> Vec<u32> {
        let w = self.w;
        let px = self.main.pixels();
        (r.top..r.bottom).flat_map(|y| px[(y * w + r.left) as usize..(y * w + r.right) as usize].iter().copied()).collect()
    }

    pub fn put_back(&mut self, r: RECT, from: &[u32]) {
        let w = self.w;
        let px = self.main.pixels();
        for (y, row) in (r.top..r.bottom).zip(from.chunks_exact((r.right - r.left).max(1) as usize)) {
            px[(y * w + r.left) as usize..(y * w + r.right) as usize].copy_from_slice(row);
        }
    }

    /// Draw an icon centred in `r`.
    pub fn icon(&mut self, icon: &Icon, r: RECT) {
        self.icon_at(icon, r, 1.0);
    }

    /// The same, resized around its centre.
    pub fn icon_at(&mut self, icon: &Icon, r: RECT, size: f32) {
        let (w, (top, bottom)) = (self.w, self.clip);
        let (sx, sy) = self.shift;
        let exact = (size - 1.0).abs() < 0.002 && sx.fract() == 0.0 && sy.fract() == 0.0;
        let k = (self.opacity * 256.0) as u32;
        // Where the icon's top left corner lands when drawn at full size.
        let (ox, oy) = ((r.left + r.right - icon.w) / 2 + sx.floor() as i32, (r.top + r.bottom - icon.h) / 2 + sy.floor() as i32);
        let (cx, cy) = (ox as f32 + sx - sx.floor() + icon.w as f32 / 2.0, oy as f32 + sy - sy.floor() + icon.h as f32 / 2.0);
        let extra = if exact { 0 } else { (icon.w.max(icon.h) as f32 * (size - 1.0).max(0.0) / 2.0).ceil() as i32 + 1 };
        let px = self.main.pixels();
        for ty in (oy - extra).max(top)..(oy + icon.h + extra).min(bottom) {
            for tx in (ox - extra).max(0)..(ox + icon.w + extra).min(w) {
                let s = if exact {
                    icon.px[((ty - oy) * icon.w + tx - ox) as usize]
                } else {
                    let at = |v: i32, c: f32, full: i32| (v as f32 + 0.5 - c) / size + full as f32 / 2.0 - 0.5;
                    sample(icon, at(tx, cx, icon.w), at(ty, cy, icon.h))
                };
                if s == 0 {
                    continue;
                }
                let s = if k < 256 { scale(s, k) } else { s };
                let keep = 255 - (s >> 24);
                let p = &mut px[(ty * w + tx) as usize];
                let mix = |b: u32| ((s >> b & 255) + (*p >> b & 255) * keep / 255).min(255);
                *p = mix(24) << 24 | mix(16) << 16 | mix(8) << 8 | mix(0);
            }
        }
    }

    pub fn show(&self, target: HDC) {
        unsafe {
            let _ = BitBlt(target, 0, 0, self.w, self.h, Some(self.main.dc), 0, 0, SRCCOPY);
        }
    }
}

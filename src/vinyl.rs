//! The record on the start menu's home page. The disc itself is worked out
//! once; only the label in its middle has to be drawn again as it turns.
use crate::{apps::Icon, canvas::lerp};

/// Part of the record that the label (the album art) covers.
pub const LABEL: f32 = 0.50;
/// 33 1/3 turns a minute, in degrees per second.
pub const SPEED: f32 = 200.0;

/// The black part: grooves, and light catching them in a hint of `tint`.
pub fn disc(size: i32, tint: (u32, u32)) -> Icon {
    let c = size as f32 / 2.0;
    let px = (0..size * size)
        .map(|i| {
            let (x, y) = ((i % size) as f32 + 0.5 - c, (i / size) as f32 + 0.5 - c);
            let d = (x * x + y * y).sqrt();
            let a = (c - d).clamp(0.0, 1.0);
            if a == 0.0 {
                return 0;
            }
            let r = d / c;
            // Fine grooves, with a few wider gaps between the songs.
            let groove = if r > 0.965 { 0.0 } else { 0.022 * (d * 2.1).sin() };
            let gap = [0.62f32, 0.75, 0.87].iter().map(|g| (1.0 - (r - g).abs() * c / 1.1).max(0.0)).fold(0.0, f32::max);
            // Two soft fans of light, opposite each other.
            let angle = y.atan2(x) + 0.9;
            let fan = angle.cos().abs().powi(10) * 0.30 * (1.0 - r * 0.35);
            let rim = (1.0 - (r - 0.985).abs() * 60.0).max(0.0) * 0.10;
            let light = (0.055 + groove + fan * 0.55 + rim - gap * 0.03).clamp(0.0, 1.0);
            let color = lerp(0xFFFFFF, if angle.cos() > 0.0 { tint.0 } else { tint.1 }, 0.55 * (fan * 5.0).min(1.0));
            let m = |s: u32| (((color >> s & 255) as f32 * light + 6.0) * a).min(255.0) as u32;
            ((a * 255.0) as u32) << 24 | m(16) << 16 | m(8) << 8 | m(0)
        })
        .collect();
    Icon { w: size, h: size, px }
}

/// Shrink a picture to `size` by averaging, so it stays calm while it turns.
pub fn label(art: &Icon, size: i32) -> Icon {
    let step = art.w.min(art.h) as f32 / size as f32;
    let px = (0..size * size)
        .map(|i| {
            let range = |v: i32, most: i32| {
                let from = (v as f32 * step) as i32;
                from.min(most - 1)..(((v + 1) as f32 * step).ceil() as i32).clamp(from.min(most - 1) + 1, most)
            };
            let (mut sum, mut n) = ([0u32; 4], 0);
            for y in range(i / size, art.h) {
                for x in range(i % size, art.w) {
                    let p = art.px[(y * art.w + x) as usize];
                    (0..4).for_each(|k| sum[k] += p >> (k * 8) & 255);
                    n += 1;
                }
            }
            (0..4).map(|k| (sum[k] / n) << (k * 8)).sum()
        })
        .collect();
    Icon { w: size, h: size, px }
}

/// A label for songs without a picture. The lighter half shows it turning.
pub fn plain_label(size: i32, (a, b): (u32, u32)) -> Icon {
    let px = (0..size * size)
        .map(|i| {
            let (x, y) = (i % size, i / size);
            let mix = lerp(a, b, (x + y) as f32 / (2 * size) as f32);
            let near = (y - size / 4).abs() <= size / 40 && (x - size / 2).abs() < size / 6;
            0xFF00_0000 | if near { lerp(mix, 0xFFFFFF, 0.8) } else { mix }
        })
        .collect();
    Icon { w: size, h: size, px }
}

/// The colour that stands out most in an icon, for a glow behind it.
pub fn main_color(icon: &Icon) -> Option<u32> {
    let (mut sum, mut total) = ([0.0f32; 3], 0.0);
    for p in icon.px.iter().filter(|p| **p >> 24 > 100) {
        let c = [p >> 16 & 255, p >> 8 & 255, p & 255].map(|v| v as f32 * 255.0 / (p >> 24) as f32);
        let (high, low) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
        let weight = (high - low) / 255.0 * high / 255.0;
        (0..3).for_each(|i| sum[i] += c[i] * weight);
        total += weight;
    }
    if total < icon.px.len() as f32 * 0.01 {
        return None; // black, white or grey
    }
    // Same colour, but bright enough to glow.
    let c = sum.map(|v| v / total);
    let up = 235.0 / c[0].max(c[1]).max(c[2]).max(1.0);
    let c = c.map(|v| (v * up).min(255.0) as u32);
    Some(c[0] << 16 | c[1] << 8 | c[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_and_shapes() {
        let icon = |p: u32| Icon { w: 8, h: 8, px: vec![p; 64] };
        assert_eq!(main_color(&icon(0xFF808080)), None);
        assert_eq!(main_color(&icon(0)), None);
        assert_eq!(main_color(&icon(0xFF800000)), Some(0xEB0000));
        let d = disc(100, (0xFF0000, 0x00FF00));
        assert!(d.px[0] == 0 && d.px[50 * 100 + 5] >> 24 == 255);
        assert!(d.px.iter().all(|p| [16, 8, 0].iter().all(|s| p >> s & 255 <= p >> 24))); // blends correctly
        for size in [1, 5, 40] {
            assert_eq!(label(&icon(0xFF102030), size).px, vec![0xFF102030; (size * size) as usize]);
        }
    }
}

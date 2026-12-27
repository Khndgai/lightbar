//! Countdown timers. They are saved, so they survive a restart of the bar.
use std::time::{SystemTime, UNIX_EPOCH};

use crate::apps;

#[derive(Clone, PartialEq, Debug)]
pub struct Timer {
    /// When it ends, or how much is left while paused; both in milliseconds.
    end: u64,
    paused: Option<u64>,
    pub label: String,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Timer {
    pub fn new(seconds: u64, label: &str) -> Self {
        Timer { end: now() + seconds * 1000, paused: None, label: label.into() }
    }
    fn left_ms(&self) -> u64 {
        self.paused.unwrap_or_else(|| self.end.saturating_sub(now()))
    }
    pub fn is_done(&self) -> bool {
        self.left_ms() == 0
    }
    pub fn is_paused(&self) -> bool {
        self.paused.is_some()
    }
    pub fn pause_or_resume(&mut self) {
        match self.paused.take() {
            Some(left) => self.end = now() + left,
            None => self.paused = Some(self.left_ms()),
        }
    }
    pub fn add(&mut self, seconds: u64) {
        self.end += seconds * 1000;
        self.paused = self.paused.map(|p| p + seconds * 1000);
    }
    /// Such as "9:41" or "1:02:03".
    pub fn text(&self) -> String {
        clock(self.left_ms().div_ceil(1000))
    }
}

fn clock(s: u64) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// "10 min", "1 h 30 min", "45 sec"
pub fn in_words(s: u64) -> String {
    let parts = [(s / 3600, "h"), (s / 60 % 60, "min"), (s % 60, "sec")];
    parts.iter().filter(|p| p.0 > 0).map(|p| format!("{} {}", p.0, p.1)).collect::<Vec<_>>().join(" ")
}

/// Understands "timer 10m", "timer 1h30m tea", "10 min timer", "timer 5"
/// (minutes) and "timer 1:30". Returns seconds and a label.
pub fn parse(typed: &str) -> Option<(u64, String)> {
    let words: Vec<&str> = typed.split_whitespace().collect();
    if !words.iter().any(|w| w.eq_ignore_ascii_case("timer")) {
        return None;
    }
    let (mut total, mut plain, mut label) = (0u64, None, Vec::new());
    for w in words.iter().filter(|w| !w.eq_ignore_ascii_case("timer")) {
        let low = w.to_lowercase();
        if let (Some(p), Some(u)) = (plain, unit(&low)) {
            total += p * u; // a number, then its unit as the next word
            plain = None;
        } else if let Some(s) = span(&low) {
            total += s;
        } else if let (Ok(n), None, true) = (low.parse::<u64>(), plain, total == 0) {
            plain = Some(n.min(100_000));
        } else {
            label.push(*w);
        }
    }
    total += plain.unwrap_or(0) * 60;
    (1..=86_400).contains(&total).then(|| (total, label.join(" ")))
}

fn unit(w: &str) -> Option<u64> {
    match w {
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3600),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60),
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1),
        _ => None,
    }
}

/// "10m", "1h30m", "1:30"
fn span(w: &str) -> Option<u64> {
    if let Some((a, b)) = w.split_once(':') {
        return Some(a.parse::<u64>().ok()?.min(1440) * 60 + b.parse::<u64>().ok().filter(|s| *s < 60)?);
    }
    let (mut total, mut rest) = (0u64, w);
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        let after = &rest[digits..];
        let letters = after.find(|c: char| c.is_ascii_digit()).unwrap_or(after.len());
        total += rest[..digits].parse::<u64>().ok()?.min(100_000) * unit(&after[..letters])?;
        rest = &after[letters..];
    }
    (total > 0).then_some(total)
}

fn file() -> std::path::PathBuf {
    apps::data_dir().join("timers.txt")
}

pub fn save(list: &[Timer]) {
    let _ = std::fs::create_dir_all(apps::data_dir());
    let line = |t: &Timer| format!("{} {} {}\n", t.end, t.paused.map_or("-".into(), |p| p.to_string()), t.label);
    let _ = std::fs::write(file(), list.iter().map(line).collect::<String>());
}

pub fn load() -> Vec<Timer> {
    let text = std::fs::read_to_string(file()).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, ' ');
            let end = p.next()?.parse().ok()?;
            let paused = p.next()?.parse().ok();
            Some(Timer { end, paused, label: p.next().unwrap_or("").into() })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn understands_how_people_type_timers() {
        for (typed, secs, label) in [
            ("timer 10m", 600, ""), ("Timer 5", 300, ""), ("timer 1h30m tea", 5400, "tea"), ("10 min timer", 600, ""),
            ("timer 90s", 90, ""), ("timer 1:30", 90, ""), ("timer 2 hours цай уух", 7200, "цай уух"), ("timer pizza 12m", 720, "pizza"),
        ] {
            assert_eq!(parse(typed), Some((secs, label.to_string())), "{typed}");
        }
        for typed in ["timer", "time 10m", "timer 0", "timer tea", "10m", "timer 99h"] {
            assert_eq!(parse(typed), None, "{typed}");
        }
        assert_eq!((clock(581).as_str(), clock(3723).as_str(), in_words(5400).as_str()), ("9:41", "1:02:03", "1 h 30 min"));
    }
}

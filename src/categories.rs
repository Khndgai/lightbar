//! Start menu categories: sorting apps the first time, and saving changes.
use std::path::PathBuf;

use crate::apps::{self, Key, Pin};

pub struct Entry {
    pub key: Key,
    pub name: String,
    pub target: String, // what a shortcut runs, when known
    pub pin: Pin,       // for putting it on the bar
}

pub struct Category {
    pub name: String,
    pub items: Vec<Key>,
    /// The Files page, which also shows folders and recent files.
    pub files: bool,
}

/// As many as fit down the side.
pub const MOST: usize = 9;

const FAVOURITES: [&str; 10] = [
    "microsoft edge", "opera gx browser", "google chrome", "file explorer", "settings", "discord", "spotify", "steam",
    "notepad", "calculator",
];
const WORK: &[&str] = &[
    "word", "excel", "powerpoint", "onenote", "outlook", "access", "publisher", "teams", "zoom", "slack", "notion",
    "visual studio", "netbeans", "intellij", "pycharm", "eclipse", "android studio", "unity", "unity hub", "lazarus",
    "arduino", "git", "github", "terminal", "docker", "postman", "notepad++", "sublime", "cursor", "python", "idle",
    "libreoffice", "acrobat", "obsidian", "claude", "virtualbox", "vmware",
];
const GAMES: &[&str] = &[
    "steam", "epic games", "xbox", "riot", "valorant", "league of legends", "minecraft", "roblox", "osu", "battle.net",
    "ubisoft", "gog", "aim lab", "aiming.pro", "puyopuyotetris2", "tetris", "solitaire", "genshin", "counter-strike",
    "dota", "fortnite", "rockstar", "ea",
];
const GAME_PLACES: &[&str] = &[
    "steam://rungameid", "steamapps\\common", "com.epicgames.launcher://apps", "\\riot games\\", "\\xboxgames\\", "roblox",
];
const CREATIVE: &[&str] = &[
    "photoshop", "premiere", "after effects", "illustrator", "lightroom", "blender", "davinci resolve", "obs", "obs studio",
    "figma", "paint", "audacity", "fl studio", "capcut", "canva", "gimp", "krita", "clip studio", "snipping tool", "photos",
    "inkscape", "vegas",
];
const SOCIAL: &[&str] = &[
    "discord", "spotify", "telegram", "whatsapp", "messenger", "instagram", "facebook", "youtube", "vlc", "netflix",
    "tiktok", "media player", "viber", "wechat", "kakaotalk",
];
const NOT_APPS: &[&str] = &["uninstall", "readme", "help", "manual", "documentation", "license", "website", "release notes"];

/// Whole words only, so "Word" doesn't match "WordPad".
fn has(name: &str, words: &[&str]) -> bool {
    words.iter().any(|w| {
        name.match_indices(w).any(|(i, _)| {
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
            edge(name[..i].chars().next_back()) && edge(name[i + w.len()..].chars().next())
        })
    })
}

/// First run: a sensible starting point the user can then change.
pub fn sort(apps: &[Entry]) -> Vec<Category> {
    let keep: Vec<(&Entry, String)> = apps.iter().map(|a| (a, a.name.to_lowercase())).filter(|a| !has(&a.1, NOT_APPS)).collect();
    let pick = |test: &dyn Fn(&Entry, &str) -> bool| -> Vec<Key> {
        keep.iter().filter(|(a, n)| test(a, n)).map(|(a, _)| a.key.clone()).collect()
    };
    let is_game = |a: &Entry, n: &str| {
        let t = a.target.to_lowercase();
        has(n, GAMES) || GAME_PLACES.iter().any(|p| t.contains(p))
    };
    // Pins made in the previous version carry over.
    let old = std::fs::read_to_string(apps::data_dir().join("start.txt")).ok();
    let favourites = match old {
        Some(t) => t.lines().map(String::from).collect(),
        None => FAVOURITES.iter().filter_map(|f| keep.iter().find(|a| a.1 == *f).map(|a| a.0.key.clone())).collect(),
    };
    let cat = |name: &str, items| Category { name: name.into(), items, files: false };
    vec![
        cat("Favorites", favourites),
        cat("Work", pick(&|a, n| has(n, WORK) && !is_game(a, n))),
        cat("Games", pick(&is_game)),
        cat("Creative", pick(&|a, n| has(n, CREATIVE) && !is_game(a, n))),
        cat("Social", pick(&|a, n| has(n, SOCIAL) && !is_game(a, n))),
        Category { name: "Files".into(), items: vec![], files: true },
    ]
}

/// How well a name matches: start of name, start of a word, anywhere.
pub fn rank(name: &str, q: &str) -> Option<u8> {
    let n = name.to_lowercase();
    if n.starts_with(q) {
        Some(0)
    } else if n.split(|c: char| !c.is_alphanumeric()).any(|p| p.starts_with(q)) {
        Some(1)
    } else {
        let words = || n.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
        // Also "vis code", or "vsc" for Visual Studio Code.
        let parts = q.contains(' ') && q.split_whitespace().all(|p| words().any(|w| w.starts_with(p)));
        let initials = q.chars().count() > 1 && words().filter_map(|w| w.chars().next()).collect::<String>().starts_with(q);
        (parts || initials || n.contains(q)).then_some(2)
    }
}

impl Category {
    /// Symbol and colours for the sidebar.
    pub fn look(&self) -> (&'static str, (u32, u32)) {
        let n = self.name.to_lowercase();
        if self.files {
            return ("\u{E8B7}", (0xFFC24B, 0xF08A24));
        }
        for (words, look) in [
            (&["favorites", "favourites", "favs"][..], ("\u{E735}", (0xFFB547, 0xFF6F61))),
            (&["work", "school", "study"][..], ("\u{E821}", (0x4C9BFF, 0x3461E8))),
            (&["games", "game", "gaming"][..], ("\u{E7FC}", (0x35D08A, 0x12977F))),
            (&["creative", "art", "design", "editing"][..], ("\u{E790}", (0xFF7AC0, 0xB44CFF))),
            (&["social", "chat", "friends"][..], ("\u{E8F2}", (0x8B7BFF, 0x5B53E8))),
            (&["music"][..], ("\u{EC4F}", (0x35D06A, 0x149C4C))),
        ] {
            if has(&n, words) {
                return look;
            }
        }
        let colors = [(0x2FC6D6, 0x1B86C4), (0xFF8F6B, 0xE2507A), (0xA3CF4B, 0x4FA048), (0xC58BFF, 0x7C5CFF)];
        let pick = n.chars().map(|c| c as usize).sum::<usize>() % colors.len();
        ("\u{E8EC}", colors[pick])
    }
}

fn file() -> PathBuf {
    apps::data_dir().join("categories.txt")
}

/// The file is plain text: "[Name]" lines with that category's items below.
/// "[+Name]" marks the Files page.
pub fn load() -> Option<Vec<Category>> {
    let cats = parse(&std::fs::read_to_string(file()).ok()?);
    (!cats.is_empty()).then_some(cats)
}

fn parse(text: &str) -> Vec<Category> {
    let mut out: Vec<Category> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let files = name.starts_with('+');
            out.push(Category { name: name.trim_start_matches('+').into(), items: vec![], files });
        } else if let Some(c) = out.last_mut() {
            c.items.push(line.into());
        }
    }
    out
}

fn write(cats: &[Category]) -> String {
    let mut out = String::new();
    for c in cats {
        out += &format!("[{}{}]\n", if c.files { "+" } else { "" }, c.name.trim_start_matches('+'));
        for i in &c.items {
            out += &format!("{i}\n");
        }
    }
    out
}

pub fn save(cats: &[Category]) {
    let _ = std::fs::create_dir_all(apps::data_dir());
    let _ = std::fs::write(file(), write(cats));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_by_whole_words_and_by_shortcut_target() {
        let e = |name: &str, target: &str| Entry { key: format!("app:{name}"), name: name.into(), target: target.into(), pin: apps::as_pin("") };
        let list = [
            e("Word", ""), e("WordPad", ""), e("Access", ""), e("Aim Lab", ""), e("Uninstall Steam", ""),
            e("Hollow Knight", "steam://rungameid/367520"), e("Discord", ""), e("Paint", ""), e("Apache NetBeans", ""),
        ];
        let c = sort(&list);
        let names = |i: usize| c[i].items.iter().map(|k| &k[4..]).collect::<Vec<_>>().join(",");
        assert_eq!(names(1), "Word,Access,Apache NetBeans");
        assert_eq!(names(2), "Aim Lab,Hollow Knight");
        assert_eq!(names(3), "Paint");
        assert_eq!(names(4), "Discord");
        assert!(c[5].files);
    }

    #[test]
    fn matches_parts_and_initials() {
        assert_eq!(rank("Visual Studio Code", "vsc"), Some(2));
        assert_eq!(rank("Visual Studio Code", "vis code"), Some(2));
        assert_eq!(rank("Visual Studio Code", "code"), Some(1));
        assert_eq!(rank("Visual Studio Code", "vis x"), None);
    }

    #[test]
    fn saved_categories_come_back_the_same() {
        let text = "[Favorites]\napp:a\n[My stuff]\n[+Files]\nC:\\notes [old].txt\n";
        let c = parse(text);
        assert_eq!(write(&c), text);
        assert!(c[2].files && c[2].items.len() == 1);
    }
}

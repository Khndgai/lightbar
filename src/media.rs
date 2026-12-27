//! What's playing, and play/pause/skip, through Windows' own media controls.
//! One quiet thread sleeps until Windows says something changed.
use std::sync::mpsc::{channel, Sender};
use std::{sync::Arc, time::Instant};
use windows::{
    Foundation::TypedEventHandler,
    Media::{Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    }, MediaPlaybackAutoRepeatMode as Repeating},
    Storage::Streams::DataReader,
    Win32::{Foundation::*, System::Com::*, UI::WindowsAndMessaging::PostMessageW},
};

use crate::apps::Icon;

pub struct Track {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub source: String,
    pub art: Option<Icon>,
    /// The same picture, large.
    pub cover: Option<Arc<Icon>>,
}

/// How far the song is, and what its player lets us change.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    at: f64, // seconds, at the moment `when`
    when: Instant,
    pub length: f64,
    pub playing: bool,
    pub can_seek: bool,
    pub shuffle: Option<bool>,
    pub repeat: Option<Repeat>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Repeat {
    Off,
    One,
    All,
}

impl Place {
    pub fn new(at: f64, length: f64, playing: bool) -> Self {
        Place { at, when: Instant::now(), length, playing, can_seek: length > 0.0, shuffle: None, repeat: None }
    }
    /// Seconds into the song, right now.
    pub fn now(&self) -> f64 {
        let on = if self.playing { self.when.elapsed().as_secs_f64() } else { 0.0 };
        (self.at + on).clamp(0.0, self.length.max(0.0))
    }
    pub fn jump(&mut self, to: f64) {
        (self.at, self.when) = (to, Instant::now());
    }
}

impl Track {
    pub fn is_spotify(&self) -> bool {
        self.source.to_lowercase().contains("spotify")
    }
}

/// A change to show: the whole track, or just whether it is playing.
pub enum Update {
    Track(Option<Track>),
    Playing(bool),
    Place(Option<Place>),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Cmd {
    Toggle,
    Next,
    Previous,
    /// Sizes for the bar and for the large picture.
    ArtSize(i32, i32),
    Seek(f64),
    Shuffle(bool),
    Repeat(Repeat),
    /// Keep `Place` up to date, or stop doing so.
    Watch(bool),
    // Sent by Windows' events:
    Players,
    Song,
    State,
    Moved,
}

pub fn start(hwnd: HWND, msg: u32, art: (i32, i32)) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let (events, target) = (tx.clone(), hwnd.0 as isize);
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let Ok(manager) = Manager::RequestAsync().and_then(|r| r.join()) else { return };
        let on = events.clone();
        let _ = manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
            let _ = on.send(Cmd::Players);
            Ok(())
        }));
        let on = events.clone();
        let _ = manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
            let _ = on.send(Cmd::Players);
            Ok(())
        }));
        let post = |u: Update| unsafe {
            let p = Box::into_raw(Box::new(u));
            if PostMessageW(Some(HWND(target as _)), msg, WPARAM(0), LPARAM(p as isize)).is_err() {
                drop(Box::from_raw(p));
            }
        };

        let mut player: Option<Player> = None;
        let mut size = art;
        let mut watching = false;
        let _ = events.send(Cmd::Players);
        while let Ok(first) = rx.recv() {
            let mut batch = vec![first];
            if matches!(first, Cmd::Players | Cmd::Song | Cmd::State | Cmd::Moved) {
                // These come in bursts; wait a moment and handle them together.
                std::thread::sleep(std::time::Duration::from_millis(80));
                batch.extend(rx.try_iter());
            }
            for c in &batch {
                let s = player.as_ref().map(|p| &p.session);
                match (c, s) {
                    (Cmd::Toggle, Some(s)) => drop(s.TryTogglePlayPauseAsync()),
                    (Cmd::Next, Some(s)) => drop(s.TrySkipNextAsync()),
                    (Cmd::Previous, Some(s)) => drop(s.TrySkipPreviousAsync()),
                    (Cmd::ArtSize(a, b), _) => size = (*a, *b),
                    (Cmd::Seek(to), Some(s)) => drop(s.TryChangePlaybackPositionAsync((*to * 1e7) as i64)),
                    (Cmd::Shuffle(on), Some(s)) => drop(s.TryChangeShuffleActiveAsync(*on)),
                    (Cmd::Repeat(r), Some(s)) => drop(s.TryChangeAutoRepeatModeAsync(match r {
                        Repeat::Off => Repeating::None,
                        Repeat::One => Repeating::Track,
                        Repeat::All => Repeating::List,
                    })),
                    (Cmd::Watch(on), _) => watching = *on,
                    _ => {}
                }
            }
            if batch.contains(&Cmd::Players) {
                drop(player.take()); // stop listening to the old one first
                player = choose(&manager).and_then(|s| Player::follow(s, &events));
            }
            if batch.iter().any(|c| matches!(c, Cmd::Players | Cmd::Song | Cmd::ArtSize(..))) {
                post(Update::Track(player.as_ref().and_then(|p| read(&p.session, size))));
            } else if batch.contains(&Cmd::State) {
                if let Some(p) = &player {
                    post(Update::Playing(is_playing(&p.session)));
                }
            }
            if watching && batch.iter().any(|c| !matches!(c, Cmd::Toggle | Cmd::Next | Cmd::Previous | Cmd::Seek(_))) {
                post(Update::Place(player.as_ref().and_then(|p| place(&p.session))));
            }
        }
    });
    tx
}

struct Player {
    session: Session,
    tokens: (i64, i64, i64),
}

impl Player {
    fn follow(session: Session, events: &Sender<Cmd>) -> Option<Self> {
        let on = events.clone();
        let song = session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            let _ = on.send(Cmd::Song);
            Ok(())
        }));
        let on = events.clone();
        let state = session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            let _ = on.send(Cmd::State);
            Ok(())
        }));
        let on = events.clone();
        let moved = session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            let _ = on.send(Cmd::Moved);
            Ok(())
        }));
        Some(Player { tokens: (song.ok()?, state.ok()?, moved.ok()?), session })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.tokens.0);
        let _ = self.session.RemovePlaybackInfoChanged(self.tokens.1);
        let _ = self.session.RemoveTimelinePropertiesChanged(self.tokens.2);
    }
}

fn source(s: &Session) -> String {
    s.SourceAppUserModelId().map(|v| v.to_string()).unwrap_or_default()
}

/// Spotify if it is open, otherwise whatever Windows considers current.
fn choose(m: &Manager) -> Option<Session> {
    let all = m.GetSessions().ok()?;
    (0..all.Size().unwrap_or(0))
        .filter_map(|i| all.GetAt(i).ok())
        .find(|s| source(s).to_lowercase().contains("spotify"))
        .or_else(|| m.GetCurrentSession().ok())
}

fn is_playing(s: &Session) -> bool {
    s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|p| p == Status::Playing)
}

fn place(s: &Session) -> Option<Place> {
    let (t, info) = (s.GetTimelineProperties().ok()?, s.GetPlaybackInfo().ok()?);
    let secs = |d: windows::core::Result<windows::Foundation::TimeSpan>| d.map_or(0.0, |d| d.Duration as f64 / 1e7);
    let start = secs(t.StartTime());
    let mut p = Place::new(secs(t.Position()) - start, (secs(t.EndTime()) - start).max(0.0), is_playing(s));
    // The position was true a while ago; add the time since (both count in
    // 100 ns from the year 1601). Some players leave this empty.
    let then = t.LastUpdatedTime().map_or(0, |d| d.UniversalTime);
    let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime() };
    let since = ((now.dwHighDateTime as i64) << 32 | now.dwLowDateTime as i64) - then;
    if p.playing && then > 0 && since > 0 && (since as f64 / 1e7) < p.length {
        p.at += since as f64 / 1e7;
    }
    let can = info.Controls().ok()?;
    p.can_seek = p.length > 0.0 && can.IsPlaybackPositionEnabled().unwrap_or(false);
    if can.IsShuffleEnabled().unwrap_or(false) {
        p.shuffle = Some(info.IsShuffleActive().and_then(|v| v.Value()).unwrap_or(false));
    }
    if can.IsRepeatEnabled().unwrap_or(false) {
        p.repeat = Some(match info.AutoRepeatMode().and_then(|v| v.Value()) {
            Ok(Repeating::Track) => Repeat::One,
            Ok(Repeating::List) => Repeat::All,
            _ => Repeat::Off,
        });
    }
    Some(p)
}

fn read(s: &Session, size: (i32, i32)) -> Option<Track> {
    let p = s.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let title = p.Title().ok()?.to_string();
    if title.is_empty() {
        return None;
    }
    let art = || -> windows::core::Result<Vec<u8>> {
        let stream = p.Thumbnail()?.OpenReadAsync()?.join()?;
        let n = stream.Size()?.min(8 << 20) as u32;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        let n = reader.LoadAsync(n)?.join()?;
        let mut bytes = vec![0u8; n as usize];
        reader.ReadBytes(&mut bytes)?;
        Ok(bytes)
    };
    let bytes = art().ok();
    let picture = |size| bytes.as_ref().and_then(|b| Icon::from_bytes(b, size));
    Some(Track {
        title,
        artist: p.Artist().map(|v| v.to_string()).unwrap_or_default(),
        playing: is_playing(s),
        source: source(s),
        art: picture(size.0),
        cover: picture(size.1).map(Arc::new),
    })
}

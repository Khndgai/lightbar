//! Slow work (icons, names, recent files) on its own thread, so it never holds
//! up a frame. Results come back as a window message with a boxed `Done`.
use std::sync::mpsc::{channel, Sender};
use windows::Win32::{Foundation::*, System::Com::*, UI::WindowsAndMessaging::PostMessageW};

use crate::{
    apps::{self, Icon, Key},
    home::{self, Pic, Usage},
};

pub enum Job {
    /// An app on the bar: its icon and proper name.
    App { key: Key, window: Option<isize>, size: i32 },
    Icon(Key, i32),
    Recent,
    /// Recent files with the program that opens each.
    Opened,
    Usage,
    /// Width, height and corner radius.
    Picture(Pic, i32, i32, f32),
}

pub enum Done {
    App { key: Key, name: String, icon: Option<Icon> },
    Icon(Key, i32, Option<Icon>),
    Recent(Vec<(Key, u64)>),
    Opened(Vec<(Key, String, String)>),
    Usage(Vec<Usage>),
    Picture(Pic, Option<Icon>),
}

pub fn start(hwnd: HWND, msg: u32) -> Sender<Job> {
    let (tx, rx) = channel();
    let target = hwnd.0 as isize;
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let mut todo: Vec<Job> = Vec::new();
        loop {
            // Newest first: after a fast scroll, what's on screen now matters most.
            todo.extend(rx.try_iter());
            let job = match todo.pop() {
                Some(j) => j,
                None => match rx.recv() {
                    Ok(j) => j,
                    Err(_) => return,
                },
            };
            let done = match job {
                Job::App { key, window, size } => {
                    let icon = apps::load_icon(&key, window.map(|h| HWND(h as _)), size);
                    Done::App { name: apps::display_name(&key), key, icon }
                }
                Job::Icon(key, size) => {
                    let icon = apps::load_icon(&key, None, size);
                    Done::Icon(key, size, icon)
                }
                Job::Recent => Done::Recent(apps::recent_files(10)),
                Job::Opened => Done::Opened(
                    apps::recent_files(40)
                        .into_iter()
                        .map(|(f, _)| {
                            let (exe, id) = apps::opens_with(&f);
                            (f, exe, id)
                        })
                        .collect(),
                ),
                Job::Usage => Done::Usage(home::usage()),
                Job::Picture(p, w, h, r) => Done::Picture(p, home::load_picture(p, w, h, r)),
            };
            let p = Box::into_raw(Box::new(done));
            unsafe {
                if PostMessageW(Some(HWND(target as _)), msg, WPARAM(0), LPARAM(p as isize)).is_err() {
                    drop(Box::from_raw(p));
                }
            }
        }
    });
    tx
}

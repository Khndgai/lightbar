//! Setting LightBar up and removing it again: the first run of a downloaded
//! copy, shortcuts, starting with Windows, and updates built from the code.
use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime},
};

use windows::{
    core::{w, Interface, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        System::{Com::*, Registry::*},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};

use crate::apps;

/// While a full-screen game runs, updates wait.
pub static BUSY: AtomicBool = AtomicBool::new(false);

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("LightBar");

/// Where the project's code lives on the PC that built this program. Copies
/// made for other people to download don't look for any.
const PROJECT: &str = if option_env!("LIGHTBAR_DOWNLOAD").is_some() { "" } else { env!("CARGO_MANIFEST_DIR") };

/// Its entry under Settings > Apps.
const UNINSTALL: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\LightBar";

/// The installed program, as opposed to a copy straight out of the build.
fn home() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("LightBar").join("lightbar.exe"))
}

pub fn is_installed() -> bool {
    match (std::env::current_exe(), home()) {
        (Ok(me), Some(home)) => apps::same(&me.to_string_lossy(), &home.to_string_lossy()),
        _ => false,
    }
}

// ---------- setting up ----------

/// A downloaded copy puts itself where programs live and starts from there.
/// Returns true if it did, so this copy can end.
pub fn set_up() -> bool {
    let Ok(me) = std::env::current_exe() else { return false };
    // Straight out of a build: whoever is working on it wants to run just that.
    let from_build = me.components().any(|c| c.as_os_str() == "target");
    if is_installed() || from_build {
        return false;
    }
    let Some(home) = home() else { return false };
    let _ = std::fs::create_dir_all(home.parent().unwrap_or(&home));
    let same = std::fs::read(&home).ok().zip(std::fs::read(&me).ok()).is_some_and(|(a, b)| a == b);
    let started = if same || !home.exists() {
        let copied = if same { Ok(0) } else { std::fs::copy(&me, &home) };
        copied.and_then(|_| Command::new(&home).spawn()).map(|_| ())
    } else {
        std::fs::read(&me).and_then(switch_to)
    };
    if let Err(e) = started {
        ask(&format!("LightBar couldn't be installed.\n\n{e}"), MB_ICONERROR);
    }
    true
}

fn ask(text: &str, how: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("LightBar"), how | MB_SETFOREGROUND | MB_TOPMOST) }
}

/// Lists LightBar under Settings > Apps, where people look to remove it.
pub fn register() {
    let Some(exe) = home().filter(|_| is_installed()) else { return };
    let path = exe.display();
    let set = |name: &str, value: &str| unsafe {
        let text: Vec<u16> = value.encode_utf16().chain([0]).collect();
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL), &HSTRING::from(name), REG_SZ.0, Some(text.as_ptr() as _), text.len() as u32 * 2);
    };
    set("DisplayName", "LightBar");
    set("DisplayVersion", env!("CARGO_PKG_VERSION"));
    set("DisplayIcon", &apps::data_dir().join("lightbar.ico").display().to_string());
    set("Publisher", "LightBar");
    set("UninstallString", &format!("\"{path}\" --uninstall"));
    let one = 1u32;
    for name in [w!("NoModify"), w!("NoRepair")] {
        unsafe {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL), name, REG_DWORD.0, Some(&one as *const u32 as _), 4);
        }
    }
}

/// Take everything away again. Windows' own taskbar comes back when the
/// running copy closes.
pub fn uninstall() {
    if !is_installed() || ask("Remove LightBar?\n\nThe Windows taskbar comes back.", MB_YESNO | MB_ICONQUESTION) != IDYES {
        return;
    }
    let too = ask("Also delete your LightBar settings, categories, notes and pictures?", MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES;
    unsafe {
        for _ in 0..50 {
            let Ok(bar) = FindWindowW(w!("LightBarWindow"), None) else { break };
            let _ = PostMessageW(Some(bar), WM_CLOSE, WPARAM(0), LPARAM(0));
            std::thread::sleep(Duration::from_millis(100));
        }
        // Its helper restores the taskbar right after.
        std::thread::sleep(Duration::from_millis(1500));
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        set_start_with_windows(false);
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL));
    }
    for place in [FOLDERID_Desktop, FOLDERID_Programs] {
        if let Some(f) = known_folder(&place) {
            let _ = std::fs::remove_file(f.join("LightBar.lnk"));
        }
    }
    let _ = std::fs::remove_file(apps::data_dir().join("shortcuts.txt"));
    if too {
        let _ = std::fs::remove_dir_all(apps::data_dir());
    }
    ask("LightBar has been removed.", MB_ICONINFORMATION);
    // A running program can't delete itself, so Windows does it a moment later.
    if let Some(home) = home() {
        let old = [home.clone(), home.with_file_name("previous.exe")].map(|p| format!("\"{}\"", p.display())).join(" ");
        let folder = home.parent().unwrap_or(&home).display().to_string();
        let _ = Command::new("cmd.exe")
            .raw_arg(format!("/d /c ping -n 3 127.0.0.1 >nul & del /q {old} & rmdir \"{folder}\""))
            .current_dir(std::env::temp_dir())
            .creation_flags(0x0800_0000)
            .spawn();
    }
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

// ---------- shortcuts ----------

/// Puts LightBar on the desktop and in Windows' app list, once. If the user
/// deletes them they stay deleted.
pub fn add_shortcuts() {
    let done = apps::data_dir().join("shortcuts.txt");
    if !is_installed() || done.exists() {
        return;
    }
    let icon = apps::data_dir().join("lightbar.ico");
    let _ = std::fs::create_dir_all(apps::data_dir());
    let _ = std::fs::write(&icon, include_bytes!("lightbar.ico"));
    let Ok(exe) = std::env::current_exe() else { return };
    let mut made = false;
    for place in [FOLDERID_Desktop, FOLDERID_Programs] {
        if let Some(f) = known_folder(&place) {
            made |= shortcut(&f.join("LightBar.lnk"), &exe, &icon).is_ok();
        }
    }
    if made {
        let _ = std::fs::write(done, "Delete this file to get the shortcuts back.\n");
    }
}

fn shortcut(at: &Path, exe: &Path, icon: &Path) -> windows::core::Result<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetIconLocation(&HSTRING::from(icon), 0)?;
        link.SetDescription(w!("LightBar"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
    }
}

// ---------- start with Windows ----------

pub fn starts_with_windows() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, NAME, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

pub fn set_start_with_windows(on: bool) {
    unsafe {
        if !on {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, NAME);
        } else if let Ok(exe) = std::env::current_exe() {
            let text: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain([0]).collect();
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, NAME, REG_SZ.0, Some(text.as_ptr() as _), text.len() as u32 * 2);
        }
    }
}

// ---------- updates ----------

/// Every few seconds, see if the project's code is newer than the last build.
/// If so, build it out of sight and switch to the new version.
pub fn watch_for_updates() {
    let project = PathBuf::from(PROJECT);
    if PROJECT.is_empty() || !is_installed() || !project.join("Cargo.toml").is_file() {
        return;
    }
    std::thread::spawn(move || {
        let built = project.join("target\\release\\lightbar.exe");
        let mut tried = None;
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let Some(code) = newest(&project) else { continue };
            let up_to_date = std::fs::metadata(&built).and_then(|m| m.modified()).is_ok_and(|t| t >= code);
            if up_to_date || tried == Some(code) || BUSY.load(Ordering::Relaxed) {
                continue;
            }
            // Wait until files stop changing, so half an update is never built.
            std::thread::sleep(Duration::from_secs(3));
            if newest(&project) != Some(code) {
                continue;
            }
            tried = Some(code); // a failed build isn't retried until something changes
            if build(&project) {
                while BUSY.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(5));
                }
                let _ = std::fs::read(&built).and_then(switch_to);
            }
        }
    });
}

/// When the code last changed.
fn newest(project: &Path) -> Option<SystemTime> {
    let when = |p: &Path| std::fs::metadata(p).ok()?.modified().ok();
    std::fs::read_dir(project.join("src")).ok()?.flatten().filter_map(|e| when(&e.path())).chain(when(&project.join("Cargo.toml"))).max()
}

fn build(project: &Path) -> bool {
    const HIDDEN: u32 = 0x0800_0000;
    const LOW_PRIORITY: u32 = 0x0000_4000;
    let user = std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join(".cargo\\bin"));
    let cargo = user.map(|b| b.join("cargo.exe")).filter(|c| c.is_file()).unwrap_or("cargo".into());
    let log = std::fs::File::create(project.join("build.log")).ok();
    let out = |f: &Option<std::fs::File>| f.as_ref().and_then(|f| f.try_clone().ok()).map_or(Stdio::null(), Stdio::from);
    Command::new(cargo)
        .args(["build", "--release"])
        .current_dir(project)
        .stdin(Stdio::null())
        .stdout(out(&log))
        .stderr(out(&log))
        .creation_flags(HIDDEN | LOW_PRIORITY)
        .status()
        .is_ok_and(|s| s.success())
}

/// Windows lets a running program be renamed, just not overwritten.
pub fn switch_to(new: Vec<u8>) -> std::io::Result<()> {
    let home = home().ok_or(std::io::ErrorKind::NotFound)?;
    if std::fs::read(&home).is_ok_and(|old| old == new) {
        return Ok(()); // nothing really changed
    }
    let previous = home.with_file_name("previous.exe");
    let _ = std::fs::remove_file(&previous);
    std::fs::rename(&home, &previous)?;
    let started = std::fs::write(&home, new).and_then(|_| Command::new(&home).spawn());
    if started.is_err() {
        // Put the working version back.
        let _ = std::fs::remove_file(&home);
        std::fs::rename(&previous, &home)?;
    }
    started.map(|_| ()) // the new copy asks this one to close
}

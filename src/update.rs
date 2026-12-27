//! New versions for people who downloaded LightBar: look on GitHub now and
//! then, and install one when they ask for it. (A copy built from the code
//! updates from the code instead, see `install.rs`.)
use std::{
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Mutex,
    },
    time::Duration,
};

use windows::{
    core::{w, PCWSTR},
    Win32::{Foundation::*, Security::Cryptography::*, UI::WindowsAndMessaging::PostMessageW},
};

use crate::{install, net};

/// Whether this copy is one that people download.
pub const DOWNLOADED: bool = option_env!("LIGHTBAR_DOWNLOAD").is_some();
/// Whether to look for new versions at all.
pub static ON: AtomicBool = AtomicBool::new(true);

const SITE: (PCWSTR, u16) = (w!("github.com"), 443);
const RELEASES: &str = "/Khndgai/lightbar/releases";
const FIRST: Duration = Duration::from_secs(40); // not while Windows is starting
const EVERY: Duration = Duration::from_secs(12 * 3600);

/// A version, and the fingerprint its setup file must have.
#[derive(Clone, PartialEq, Debug)]
struct Release {
    version: String,
    sha256: String,
}

static FOUND: Mutex<Option<Release>> = Mutex::new(None);

/// The newer version that is waiting, if there is one.
pub fn waiting() -> Option<String> {
    FOUND.lock().ok()?.as_ref().map(|r| r.version.clone())
}

/// Look for new versions from now on. `msg` is posted when there is one.
pub fn start(bar: HWND, msg: u32) {
    if !DOWNLOADED || !install::is_installed() {
        return;
    }
    let bar = bar.0 as isize;
    std::thread::spawn(move || {
        std::thread::sleep(FIRST);
        loop {
            if let Some(r) = latest().filter(|r| ON.load(Relaxed) && is_newer(&r.version, env!("CARGO_PKG_VERSION"))) {
                if let Ok(mut f) = FOUND.lock() {
                    *f = Some(r);
                }
                tell(bar, msg, true);
            }
            std::thread::sleep(EVERY);
        }
    });
}

fn tell(bar: isize, msg: u32, good: bool) {
    unsafe {
        let _ = PostMessageW(Some(HWND(bar as _)), msg, WPARAM(good as usize), LPARAM(0));
    }
}

/// Download the waiting version and switch to it. It asks this copy to close,
/// so `msg` is only posted if something went wrong.
pub fn install_now(bar: HWND, msg: u32) {
    static WORKING: AtomicBool = AtomicBool::new(false);
    let Some(release) = FOUND.lock().ok().and_then(|f| f.clone()) else { return };
    if WORKING.swap(true, Relaxed) {
        return;
    }
    let bar = bar.0 as isize;
    std::thread::spawn(move || {
        let done = download(&release).is_some_and(|program| install::switch_to(program).is_ok());
        if !done {
            WORKING.store(false, Relaxed);
            tell(bar, msg, false);
        }
    });
}

fn latest() -> Option<Release> {
    let text = net::get(SITE.0, SITE.1, &format!("{RELEASES}/latest/download/latest.txt"), 1000)?;
    read(&String::from_utf8(text).ok()?)
}

/// The setup file, if it is exactly the one that was published.
fn download(r: &Release) -> Option<Vec<u8>> {
    let file = net::get(SITE.0, SITE.1, &format!("{RELEASES}/download/v{}/LightBar-Setup.exe", r.version), 64 << 20)?;
    (sha256(&file)? == r.sha256).then_some(file)
}

/// "1.6.0", a space, and the fingerprint.
fn read(text: &str) -> Option<Release> {
    let mut words = text.split_whitespace();
    let (version, sha256) = (words.next()?, words.next()?.to_lowercase());
    parts(version)?;
    (sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit())).then(|| Release { version: version.into(), sha256 })
}

fn parts(version: &str) -> Option<[u32; 3]> {
    let v: Vec<u32> = version.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    v.try_into().ok()
}

fn is_newer(a: &str, b: &str) -> bool {
    matches!((parts(a), parts(b)), (Some(a), Some(b)) if a > b)
}

fn sha256(data: &[u8]) -> Option<String> {
    let mut out = [0u8; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) }.ok().ok()?;
    Some(out.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_fingerprints() {
        assert!(is_newer("1.10.0", "1.9.9") && is_newer("2.0.0", "1.9.9") && !is_newer("1.5.0", "1.5.0") && !is_newer("1.4.9", "1.5.0"));
        assert!(!is_newer("1.6", "1.5.0") && !is_newer("1.6.0-beta", "1.5.0") && !is_newer("", "1.5.0"));
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256(b"abc").as_deref(), Some(abc));
        assert_eq!(read(&format!("1.6.0 {}\r\n", abc.to_uppercase())), Some(Release { version: "1.6.0".into(), sha256: abc.into() }));
        for bad in ["", "1.6.0", "../../x 00", "1.6.0 xyz", "<html> <body>"] {
            assert_eq!(read(bad), None);
        }
    }

    /// Run on GitHub after publishing: is the download really there and intact?
    #[test]
    #[ignore = "needs the internet"]
    fn the_published_version_can_be_downloaded() {
        let r = latest().expect("latest.txt");
        assert_eq!(r.version, env!("CARGO_PKG_VERSION"));
        assert!(download(&r).expect("a setup file with the right fingerprint").starts_with(b"MZ"));
    }
}

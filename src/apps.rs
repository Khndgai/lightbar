//! Finding open windows, working out which app they belong to, icons, pins.
use std::{collections::HashMap, mem::size_of, path::{Path, PathBuf}};

use crate::canvas::Dib;
use windows::{
    core::{Interface, BOOL, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*, Imaging::*},
        Storage::{
            EnhancedStorage::PKEY_AppUserModel_ID, FileSystem::WIN32_FIND_DATAW,
            Packaging::Appx::GetApplicationUserModelId,
        },
        System::{Com::*, Threading::*},
        UI::{
            Shell::{PropertiesSystem::*, *},
            WindowsAndMessaging::*,
        },
    },
};

/// Pinned/grouped apps are identified by exe path, or "app:<AUMID>" for Store apps.
pub type Key = String;

/// Premultiplied ARGB pixels, ready to blend.
pub struct Icon {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Icon {
    fn from_bitmap(b: HBITMAP) -> Option<Self> {
        unsafe {
            let mut info = BITMAP::default();
            GetObjectW(b.into(), size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as _));
            let (w, h) = (info.bmWidth, info.bmHeight.abs());
            if w <= 0 || h <= 0 {
                return None;
            }
            let mut px = vec![0u32; (w * h) as usize];
            let mut head = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let lines = GetDIBits(dc, b, 0, h as u32, Some(px.as_mut_ptr() as _), &mut head, DIB_RGB_COLORS);
            let _ = DeleteDC(dc);
            if lines == 0 || px.iter().all(|p| *p == 0) {
                return None;
            }
            if px.iter().all(|p| p >> 24 == 0) {
                px.iter_mut().for_each(|p| *p |= 0xff00_0000); // no transparency info
            }
            Some(Icon::from_pixels(w, h, px))
        }
    }

    fn from_pixels(w: i32, h: i32, mut px: Vec<u32>) -> Self {
        // Some sources store full-strength colour under soft edges, which makes
        // them jagged when blended. Scale the colour by its transparency.
        if px.iter().any(|p| (p >> 16 & 255).max(p >> 8 & 255).max(p & 255) > p >> 24) {
            for p in &mut px {
                let a = *p >> 24;
                let f = |s: u32| ((*p >> s & 255) * a + 127) / 255;
                *p = a << 24 | f(16) << 16 | f(8) << 8 | f(0);
            }
        }
        let mut icon = Icon { w, h, px };
        icon.round_if_square();
        icon
    }

    /// Icons that fill their whole square get softly rounded corners.
    fn round_if_square(&mut self) {
        let (w, h) = (self.w, self.h);
        let corners = [0, w - 1, (h - 1) * w, h * w - 1];
        if corners.iter().any(|i| self.px[*i as usize] >> 24 < 200) {
            return;
        }
        self.round_corners((w.min(h) as f32 * 0.22).min(20.0)); // less for large pictures
    }

    fn round_corners(&mut self, r: f32) {
        if r < 1.0 {
            return;
        }
        let (w, h) = (self.w, self.h);
        for y in 0..h {
            for x in 0..w {
                let d = |v: i32, n: i32| ((v as f32 + 0.5 - n as f32 / 2.0).abs() - (n as f32 / 2.0 - r)).max(0.0);
                let (dx, dy) = (d(x, w), d(y, h));
                let k = ((r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0) * 256.0) as u32;
                let p = &mut self.px[(y * w + x) as usize];
                let f = |s: u32| ((*p >> s & 255) * k) >> 8;
                *p = f(24) << 24 | f(16) << 16 | f(8) << 8 | f(0);
            }
        }
    }

    /// Load a picture file, smoothly scaled to `size`.
    fn from_file(path: &Path, size: i32) -> Option<Self> {
        Icon::from_bytes(&std::fs::read(path).ok()?, size)
    }

    /// Decode a PNG, JPEG etc. Pictures that aren't square are cropped.
    pub fn from_bytes(data: &[u8], size: i32) -> Option<Self> {
        Icon::from_frames(data, size, 1)?.into_iter().next()
    }

    /// The same for an animation: up to `most` frames spread across it.
    pub fn from_frames(data: &[u8], size: i32, most: u32) -> Option<Vec<Self>> {
        unsafe {
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let stream = wic.CreateStream().ok()?;
            stream.InitializeFromMemory(data).ok()?;
            let file = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
            let n = file.GetFrameCount().ok()?.max(1);
            let take = n.min(most);
            Some((0..take).filter_map(|i| Icon::from_frame(&wic, &file.GetFrame(i * n / take).ok()?, size)).collect())
        }
    }

    /// Any picture, cropped to fill `w` by `h` and turned the way it was taken.
    pub fn picture(data: &[u8], w: i32, h: i32, radius: f32) -> Option<Self> {
        unsafe {
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let stream = wic.CreateStream().ok()?;
            stream.InitializeFromMemory(data).ok()?;
            let file = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
            let frame = file.GetFrame(0).ok()?;
            // Phones save photos sideways, with a note saying how to turn them.
            let turn = photo_turn(data).unwrap_or(1);
            // Shrink before turning, so a huge photo isn't held in full.
            let (mut fw, mut fh) = (0u32, 0u32);
            frame.GetSize(&mut fw, &mut fh).ok()?;
            let side = turn == 6 || turn == 8;
            let (tw, th) = if side { (h as u32, w as u32) } else { (w as u32, h as u32) };
            let k = (tw as f64 / fw.max(1) as f64).max(th as f64 / fh.max(1) as f64);
            let (sw, sh) = (((fw as f64 * k).round() as u32).max(tw), ((fh as f64 * k).round() as u32).max(th));
            let argb = wic.CreateFormatConverter().ok()?;
            argb.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
            let small = wic.CreateBitmapScaler().ok()?;
            small.Initialize(&argb, sw, sh, WICBitmapInterpolationModeFant).ok()?;
            let part = WICRect { X: ((sw - tw) / 2) as i32, Y: ((sh - th) / 2) as i32, Width: tw as i32, Height: th as i32 };
            let mut bytes = vec![0u8; (w * h * 4) as usize];
            small.CopyPixels(&part, tw * 4, &mut bytes).ok()?;
            let px = bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            let px = turned(px, w, h, turn);
            let mut icon = Icon { w, h, px };
            icon.round_corners(radius);
            Some(icon)
        }
    }

    fn from_frame(wic: &IWICImagingFactory, frame: &IWICBitmapFrameDecode, size: i32) -> Option<Self> {
        unsafe {
            let argb = wic.CreateFormatConverter().ok()?;
            argb.Initialize(frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
                .ok()?;
            let (mut w, mut h) = (0u32, 0u32);
            argb.GetSize(&mut w, &mut h).ok()?;
            let (short, s) = (w.min(h).max(1), size as u32);
            let (w, h) = ((w * s / short).max(s), (h * s / short).max(s));
            let small = wic.CreateBitmapScaler().ok()?;
            small.Initialize(&argb, w, h, WICBitmapInterpolationModeFant).ok()?;
            let part = WICRect { X: ((w - s) / 2) as i32, Y: ((h - s) / 2) as i32, Width: size, Height: size };
            let mut bytes = vec![0u8; (size * size * 4) as usize];
            small.CopyPixels(&part, s * 4, &mut bytes).ok()?;
            let px = bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            Some(Icon::from_pixels(size, size, px))
        }
    }

    /// Copy any icon, at the size it was made for.
    pub fn from_handle(i: HICON) -> Option<Self> {
        let size = unsafe {
            let mut info = ICONINFO::default();
            GetIconInfo(i, &mut info).ok()?;
            let from = if info.hbmColor.is_invalid() { info.hbmMask } else { info.hbmColor };
            let mut b = BITMAP::default();
            GetObjectW(from.into(), size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as _));
            let _ = DeleteObject(info.hbmColor.into());
            let _ = DeleteObject(info.hbmMask.into());
            b.bmWidth.clamp(8, 256)
        };
        Icon::from_hicon(i, size)
    }

    /// Resized by averaging, which keeps small icons smooth.
    pub fn fit(&self, size: i32) -> Self {
        if (self.w, self.h) == (size, size) || size <= 0 {
            return Icon { w: self.w, h: self.h, px: self.px.clone() };
        }
        let (kx, ky) = (self.w as f32 / size as f32, self.h as f32 / size as f32);
        // How much of each source pixel falls inside a result pixel.
        let parts = |i: i32, k: f32, n: i32| -> Vec<(i32, f32)> {
            let (a, b) = if k >= 1.0 { (i as f32 * k, (i + 1) as f32 * k) } else { ((i as f32 + 0.5) * k - 0.5, (i as f32 + 0.5) * k + 0.5) };
            (a.floor() as i32..b.ceil() as i32).map(|s| (s.clamp(0, n - 1), (b.min(s as f32 + 1.0) - a.max(s as f32)).max(0.0))).collect()
        };
        let mut px = Vec::with_capacity((size * size) as usize);
        for y in 0..size {
            let rows = parts(y, ky, self.h);
            for x in 0..size {
                let (mut sum, mut total) = ([0.0f32; 4], 0.0);
                for (sx, wx) in parts(x, kx, self.w) {
                    for (sy, wy) in &rows {
                        let (p, w) = (self.px[(sy * self.w + sx) as usize], wx * wy);
                        for (c, v) in sum.iter_mut().enumerate() {
                            *v += (p >> (c * 8) & 255) as f32 * w;
                        }
                        total += w;
                    }
                }
                px.push((0..4).fold(0, |o, c| o | ((sum[c] / total + 0.5) as u32).min(255) << (c * 8)));
            }
        }
        Icon { w: size, h: size, px }
    }

    /// Draw on black and on white; the difference between them is the transparency.
    fn from_hicon(i: HICON, size: i32) -> Option<Self> {
        let draw = |back: u32| unsafe {
            let mut d = Dib::new(size, size)?;
            d.pixels().fill(back);
            DrawIconEx(d.dc, 0, 0, i, size, size, 0, None, DI_NORMAL).ok()?;
            Some(d.pixels().to_vec())
        };
        let (black, white) = (draw(0)?, draw(0xffffff)?);
        let px = black
            .iter()
            .zip(&white)
            .map(|(b, w)| {
                let a = 255 - (w >> 8 & 255).saturating_sub(b >> 8 & 255);
                a << 24 | b & 0xffffff
            })
            .collect();
        Some(Icon::from_pixels(size, size, px))
    }
}

pub fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

pub fn title(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn class(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn belongs_on_taskbar(h: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
        if !ex.contains(WS_EX_APPWINDOW) {
            let owned = GetWindow(h, GW_OWNER).map(|o| !o.is_invalid()).unwrap_or(false);
            if owned || ex.contains(WS_EX_TOOLWINDOW) || ex.contains(WS_EX_NOACTIVATE) {
                return false;
            }
        }
        // "Cloaked" = on another virtual desktop, or a suspended Store app.
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        cloaked == 0 && GetWindowTextLengthW(h) > 0 && class(h) != "Progman"
    }
}

pub fn list_windows() -> Vec<HWND> {
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> BOOL {
        let out = &mut *(out.0 as *mut Vec<HWND>);
        if belongs_on_taskbar(h) {
            out.push(h);
        }
        true.into()
    }
    let mut v: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

pub fn window_key(h: HWND) -> Option<Key> {
    unsafe {
        // Older Store apps all live in one host process, so ask the window itself.
        if class(h) == "ApplicationFrameWindow" {
            let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
            let id = store.GetValue(&PKEY_AppUserModel_ID).ok()?.to_string();
            return (!id.is_empty()).then(|| format!("app:{id}"));
        }
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        process_key(pid)
    }
}

/// The program file a window belongs to.
pub fn program_of(h: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut buf, mut n) = ([0u16; 1024], 1024u32);
        let got = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(p);
        got.ok().map(|_| String::from_utf16_lossy(&buf[..n as usize]))
    }
}

/// Which app a process belongs to.
pub fn process_key(pid: u32) -> Option<Key> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let key = if GetApplicationUserModelId(p, &mut n, Some(PWSTR(buf.as_mut_ptr()))) == ERROR_SUCCESS
            && n > 1
        {
            Some(format!("app:{}", String::from_utf16_lossy(&buf[..n as usize - 1])))
        } else {
            n = buf.len() as u32;
            QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n)
                .ok()
                .map(|_| String::from_utf16_lossy(&buf[..n as usize]))
        };
        let _ = CloseHandle(p);
        key
    }
}

fn shell_path(key: &str) -> String {
    match key.strip_prefix("app:") {
        Some(id) => format!("shell:AppsFolder\\{id}"),
        None => key.to_string(),
    }
}

/// A quick stand-in until the real name is loaded.
pub fn short_name(key: &str) -> String {
    key.rsplit(['\\', '!']).next().unwrap_or(key).trim_end_matches(".exe").to_string()
}

pub fn display_name(key: &str) -> String {
    unsafe {
        let item: windows::core::Result<IShellItem> =
            SHCreateItemFromParsingName(&HSTRING::from(shell_path(key)), None);
        if let Ok(s) = item.and_then(|i| i.GetDisplayName(SIGDN_NORMALDISPLAY)) {
            let name = s.to_string().unwrap_or_default();
            CoTaskMemFree(Some(s.0 as _));
            return name.trim_end_matches(".exe").to_string();
        }
    }
    key.rsplit('\\').next().unwrap_or(key).to_string()
}

/// Folders everyone uses, wherever they live on this PC.
pub fn user_folders() -> Vec<String> {
    let ids = [FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Music, FOLDERID_Videos];
    ids.iter()
        .filter_map(|id| unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as _));
            s
        })
        .collect()
}

/// The last few files opened on this PC, newest first.
/// The files opened last, and how many seconds ago.
pub fn recent_files(most: usize) -> Vec<(String, u64)> {
    let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Microsoft\\Windows\\Recent");
    let mut links: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    links.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out: Vec<(String, u64)> = Vec::new();
    for (when, link) in links.into_iter().take(most * 4) {
        if out.len() == most {
            break;
        }
        // Skip network paths: checking them can hang when the network is down.
        if let Some(f) = resolve_lnk(&link).filter(|f| !f.starts_with("\\\\") && Path::new(f).is_file()) {
            if !out.iter().any(|o| o.0 == f) {
                out.push((f, when.elapsed().map_or(0, |d| d.as_secs())));
            }
        }
    }
    out
}

pub fn show_in_folder(path: &str) {
    run("explorer.exe".into(), format!("/select,\"{path}\""));
}

/// Starting a program can take a while, so do it without holding up the bar.
fn run(file: String, args: String) {
    run_as(file, args, false);
}

fn run_as(file: String, args: String, admin: bool) {
    let file = newest_version(&file).unwrap_or(file);
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let (file, args) = (HSTRING::from(file), HSTRING::from(args));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC, // finish before this thread ends
            lpVerb: if admin { windows::core::w!("runas") } else { PCWSTR::null() },
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut info);
        CoUninitialize();
    });
}

/// Ask the user for a file or folder.
/// Turn pixels upright. `w` and `h` are the size they end up with.
fn turned(px: Vec<u32>, w: i32, h: i32, turn: u16) -> Vec<u32> {
    let from = |x: i32, y: i32| match turn {
        3 => (h - 1 - y) * w + w - 1 - x,
        6 => (w - 1 - x) * h + y,
        8 => x * h + h - 1 - y,
        _ => y * w + x,
    };
    if turn < 2 { px } else { (0..w * h).map(|i| px[from(i % w, i / w) as usize]).collect() }
}

/// The orientation in a JPEG's EXIF block: 1 is upright, 3, 6 and 8 are turned.
fn photo_turn(d: &[u8]) -> Option<u16> {
    if d.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut at = 2;
    loop {
        let (mark, size) = (d.get(at..at + 2)?, u16::from_be_bytes(d.get(at + 2..at + 4)?.try_into().ok()?) as usize);
        if mark[0] != 0xFF || mark[1] == 0xDA {
            return None; // the picture itself starts here
        }
        let block = d.get(at + 4..at + 2 + size)?;
        if mark[1] == 0xE1 && block.starts_with(b"Exif\0\0") {
            let t = &block[6..];
            let little = t.starts_with(b"II");
            let two = |i: usize| t.get(i..i + 2).map(|b| if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
            let four = |i: usize| t.get(i..i + 4).map(|b| [b[0], b[1], b[2], b[3]]).map(|b| if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) });
            let list = four(4)? as usize;
            return (0..two(list)? as usize).map(|i| list + 2 + i * 12).find(|e| two(*e) == Some(274)).and_then(|e| two(e + 8));
        }
        at += 2 + size;
    }
}

/// Ask for a picture.
pub fn pick_picture() -> Option<String> {
    choose(false, true)
}

pub fn pick(folder: bool) -> Option<String> {
    choose(folder, false)
}

fn choose(folder: bool, picture: bool) -> Option<String> {
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut o = d.GetOptions().ok()? | FOS_FORCEFILESYSTEM | FOS_NODEREFERENCELINKS;
        if folder {
            o |= FOS_PICKFOLDERS;
        }
        d.SetOptions(o).ok()?;
        if picture {
            let kinds = windows::core::w!("*.png;*.jpg;*.jpeg;*.jfif;*.bmp;*.gif;*.webp;*.heic;*.avif;*.tif;*.tiff;*.ico");
            let filter = |name, spec| Common::COMDLG_FILTERSPEC { pszName: name, pszSpec: spec };
            let _ = d.SetFileTypes(&[filter(windows::core::w!("Pictures"), kinds), filter(windows::core::w!("All files"), windows::core::w!("*.*"))]);
        }
        d.Show(None).ok()?;
        let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

pub fn launch(key: &str) {
    run(shell_path(key), String::new());
}

pub fn launch_with(key: &str, args: &str) {
    run(shell_path(key), args.into());
}

/// Windows asks for permission first.
pub fn launch_as_admin(key: &str) {
    run_as(shell_path(key), String::new(), true);
}

/// Some apps, such as Discord, live in a folder per version, so after an update
/// the old path is gone. Find the version that is there now.
fn newest_version(path: &str) -> Option<String> {
    let p = Path::new(path);
    let (dir, name) = (p.parent()?, p.file_name()?);
    if !dir.file_name()?.to_str()?.starts_with("app-") || p.exists() {
        return None;
    }
    let all = std::fs::read_dir(dir.parent()?).ok()?.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("app-"));
    let best = all.map(|e| e.path().join(name)).filter(|f| f.is_file()).max_by_key(|f| f.metadata().and_then(|m| m.modified()).ok())?;
    Some(best.to_string_lossy().into_owned())
}

/// The program that opens this kind of file: its path, and its name if it came
/// from the Store.
pub fn opens_with(path: &str) -> (String, String) {
    let end = Path::new(path).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let ask = |what| {
        let (mut buf, mut n) = ([0u16; 400], 400u32);
        let r = unsafe { AssocQueryStringW(ASSOCF_NONE, what, &HSTRING::from(end.as_str()), PCWSTR::null(), Some(PWSTR(buf.as_mut_ptr())), &mut n) };
        let n = buf.iter().position(|c| *c == 0).unwrap_or(0);
        if r.is_ok() { String::from_utf16_lossy(&buf[..n]) } else { String::new() }
    };
    if end.is_empty() { Default::default() } else { (ask(ASSOCSTR_EXECUTABLE), ask(ASSOCSTR_APPID)) }
}

/// What a browser calls its private windows, and how to open one.
pub fn private_window(key: &str) -> Option<(&'static str, &'static str)> {
    let exe = key.rsplit('\\').next()?.to_lowercase();
    Some(match exe.as_str() {
        "chrome.exe" | "brave.exe" | "vivaldi.exe" | "chromium.exe" => ("New incognito window", "--incognito"),
        "msedge.exe" => ("New InPrivate window", "--inprivate"),
        "firefox.exe" | "zen.exe" | "librewolf.exe" => ("New private window", "-private-window"),
        "opera.exe" | "opera_gx.exe" => ("New private window", "--private"),
        _ => return None,
    })
}

/// Many apps put the number of unread messages in their title: "(3) Discord".
pub fn unread(title: &str) -> u32 {
    let inner = title.trim_start().strip_prefix('(').and_then(|t| t.split_once(')'));
    inner.and_then(|(n, _)| n.trim_end_matches('+').parse().ok()).filter(|n| *n < 10_000).unwrap_or(0)
}

/// End an app that doesn't respond.
pub fn force_quit(windows: &[HWND]) {
    let mut done = vec![];
    for h in windows {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(*h, Some(&mut pid));
            if pid == 0 || done.contains(&pid) {
                continue;
            }
            done.push(pid);
            if let Ok(p) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(p, 1);
                let _ = CloseHandle(p);
            }
        }
    }
}

const fn prop(fmtid: u128, pid: u32) -> PROPERTYKEY {
    PROPERTYKEY { fmtid: windows::core::GUID::from_u128(fmtid), pid }
}
const PACKAGE_FOLDER: PROPERTYKEY = prop(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3, 15);
const SMALL_LOGO: PROPERTYKEY = prop(0x86d40b4d_9069_443c_819a_2a54090dccec, 2);

const LINK_ARGUMENTS: PROPERTYKEY = prop(0x436f2667_14e2_4feb_b30a_146c53b5b674, 100);
const LINK_TARGET: PROPERTYKEY = prop(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25, 2);

/// What a start menu shortcut runs, e.g. "steam://rungameid/..." for a game.
pub fn shortcut_target(item: &IShellItem) -> String {
    unsafe {
        let Ok(s) = item.cast::<IShellItem2>().and_then(|i| i.GetString(&LINK_TARGET)) else { return String::new() };
        let v = s.to_string().unwrap_or_default();
        CoTaskMemFree(Some(s.0 as _));
        v
    }
}

/// Windows hands out Store app icons on a coloured square. Apps also ship a
/// version without it ("unplated"), so find that file in the app's folder.
fn store_logo(key: &str, px: i32) -> Option<PathBuf> {
    let read = |item: &IShellItem2, k: &PROPERTYKEY| unsafe {
        let s = item.GetString(k).ok()?;
        let v = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as _));
        v
    };
    let item: IShellItem2 = unsafe { SHCreateItemFromParsingName(&HSTRING::from(shell_path(key)), None).ok()? };
    let logo = PathBuf::from(read(&item, &PACKAGE_FOLDER)?).join(read(&item, &SMALL_LOGO)?);
    let names = std::fs::read_dir(logo.parent()?).ok()?.flatten().filter_map(|e| e.file_name().into_string().ok());
    let best = best_logo(logo.file_name()?.to_str()?, names, px)?;
    Some(logo.with_file_name(best))
}

/// Picks e.g. "Logo.targetsize-48_altform-unplated.png" for "Logo.png".
fn best_logo(logo: &str, files: impl Iterator<Item = String>, px: i32) -> Option<String> {
    let stem = logo.split('.').next()?.to_lowercase();
    files
        .filter_map(|f| {
            let low = f.to_lowercase();
            let rest = low.strip_prefix(&stem)?.strip_prefix('.')?;
            if !rest.ends_with(".png") || !rest.contains("altform-unplated") || rest.contains("contrast") {
                return None;
            }
            let digits = rest.split("targetsize-").nth(1)?;
            let size: i32 = digits.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
            // Smallest one that is big enough, otherwise the biggest there is.
            Some(((size < px, if size < px { -size } else { size }), f))
        })
        .min()
        .map(|t| t.1)
}

pub fn load_icon(key: &str, window: Option<HWND>, px: i32) -> Option<Icon> {
    if key.starts_with("app:") {
        if let Some(icon) = store_logo(key, px).and_then(|f| Icon::from_file(&f, px)) {
            return Some(icon);
        }
    }
    unsafe {
        let item: windows::core::Result<IShellItemImageFactory> =
            SHCreateItemFromParsingName(&HSTRING::from(shell_path(key)), None);
        if let Ok(b) = item.and_then(|i| i.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY)) {
            let icon = Icon::from_bitmap(b);
            let _ = DeleteObject(b.into());
            if icon.is_some() {
                return icon;
            }
        }
        if let Some(h) = window {
            let mut r = 0usize;
            SendMessageTimeoutW(h, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG, 100, Some(&mut r));
            if r == 0 {
                r = GetClassLongPtrW(h, GCLP_HICON);
            }
            if r != 0 {
                return Icon::from_hicon(HICON(r as _), px);
            }
        }
        let mut info = SHFILEINFOW::default();
        SHGetFileInfoW(
            &HSTRING::from(key),
            Default::default(),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if info.hIcon.is_invalid() {
            return None;
        }
        let icon = Icon::from_hicon(info.hIcon, px);
        let _ = DestroyIcon(info.hIcon);
        icon
    }
}

// ---------- pins ----------

/// An app on the bar, and which windows belong to it.
#[derive(Clone, Debug, PartialEq)]
pub struct Pin {
    pub key: Key,
    /// Folder and name of the program behind a launcher such as Discord's.
    stub: Option<(String, String)>,
}

impl Pin {
    /// Is `other` this same app?
    pub fn covers(&self, other: &str) -> bool {
        if same(&self.key, other) {
            return true;
        }
        let split = |k: &str| k.rsplit_once('\\').map(|(d, n)| (d.to_lowercase(), n.to_lowercase()));
        let Some((dir, name)) = self.stub.clone().or_else(|| split(&self.key)) else { return false };
        // These run from a folder per version, next to the launcher.
        split(other).is_some_and(|(d, n)| n == name && d.strip_prefix(&dir).is_some_and(|rest| rest.starts_with("\\app-")))
    }
}

/// The start menu knows desktop apps by another name than their windows do, so
/// find out which program is behind one.
pub fn as_pin(key: &str) -> Pin {
    if !key.starts_with("app:") {
        return Pin { key: key.into(), stub: None };
    }
    let item: Option<IShellItem2> = unsafe { SHCreateItemFromParsingName(&HSTRING::from(shell_path(key)), None).ok() };
    let read = |k: &PROPERTYKEY| unsafe {
        let Some(s) = item.as_ref().and_then(|i| i.GetString(k).ok()) else { return String::new() };
        let v = s.to_string().unwrap_or_default();
        CoTaskMemFree(Some(s.0 as _));
        v
    };
    let target = read(&LINK_TARGET);
    if !Path::new(&target).is_file() {
        return Pin { key: key.into(), stub: None };
    }
    pin_for(key, &target, &read(&LINK_ARGUMENTS))
}

fn pin_for(key: &str, target: &str, args: &str) -> Pin {
    let low = target.to_lowercase();
    let mut pin = Pin { key: key.into(), stub: None };
    if low.ends_with("\\update.exe") {
        // Update.exe --processStart Discord.exe
        let mut words = args.split_whitespace().skip_while(|w| !w.eq_ignore_ascii_case("--processStart")).skip(1);
        let name = words.next().map(|n| n.trim_matches('"').to_lowercase());
        pin.stub = name.zip(low.rsplit_once('\\')).map(|(n, (dir, _))| (dir.into(), n));
    } else if low.ends_with(".exe") && args.trim().is_empty() {
        pin.key = target.into();
    }
    pin
}

// ---------- saved settings ----------

/// Smallest and largest sizes that can be chosen.
pub const ICON: (i32, i32) = (16, 48);
pub const HEIGHT: (i32, i32) = (36, 72);
pub const TILE: (i32, i32) = (28, 64);
/// The bar is at least this much higher than its icons.
pub const ROOM: i32 = 12;


#[derive(Clone)]
pub struct Settings {
    pub pins: Vec<Key>,
    /// Sizes before scaling: icons on the bar, the bar itself, icons in the menu.
    pub icon: i32,
    pub height: i32,
    pub tile: i32,
    /// Slide out of the way while the mouse is elsewhere.
    pub auto_hide: bool,
    /// Start and the apps on the left instead of in the middle.
    pub left: bool,
    pub top: bool,
    pub glass: u8,
    pub city: String,
    pub weather: bool,
    pub stats: bool,
    pub music: bool,
    pub palette: u8,
    pub animations: bool,
    /// Stand in for the Windows taskbar.
    pub replace: bool,
    pub clipboard: bool,
    pub previews: bool,
    pub levels: bool,
    pub updates: bool,
    pub win_key: bool,
}

pub fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("LightBar")
}

fn file() -> PathBuf {
    data_dir().join("settings.txt")
}

impl Settings {
    pub fn load() -> Self {
        let text = std::fs::read_to_string(file()).ok();
        let find = |k: &str| {
            text.iter().flat_map(|t| t.lines()).find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).map(String::from)
        };
        let size = |k: &str, (least, most): (i32, i32), normal: i32| find(k).and_then(|v| v.parse().ok()).unwrap_or(normal).clamp(least, most);
        let mut s = Settings {
            pins: match &text {
                Some(t) => t.lines().filter_map(|l| l.strip_prefix("pin=")).map(String::from).collect(),
                None => import_pins(),
            },
            icon: size("icon_size", ICON, 24),
            height: size("bar_height", HEIGHT, 44),
            tile: size("menu_icon_size", TILE, 40),
            auto_hide: find("auto_hide").is_some_and(|v| v == "1"),
            left: find("apps_left").is_some_and(|v| v == "1"),
            top: find("top").is_some_and(|v| v == "1"),
            glass: find("glass").and_then(|v| v.parse().ok()).unwrap_or(0),
            city: find("city").unwrap_or_else(|| "Ulaanbaatar".into()),
            weather: find("weather").is_none_or(|v| v == "1"),
            stats: find("stats").is_none_or(|v| v == "1"),
            music: find("music").is_none_or(|v| v == "1"),
            animations: find("animations").is_none_or(|v| v == "1"),
            win_key: find("win_key").is_none_or(|v| v == "1"),
            previews: find("previews").is_none_or(|v| v == "1"),
            levels: find("levels").is_none_or(|v| v == "1"),
            updates: find("updates").is_none_or(|v| v == "1"),
            clipboard: find("clipboard").is_none_or(|v| v == "1"),
            replace: find("replace").is_none_or(|v| v == "1"),
            palette: find("colors").and_then(|v| v.parse().ok()).unwrap_or(0),
        };
        s.icon = s.icon.min(s.height - ROOM);
        if text.is_none() {
            s.save();
        }
        s
    }
    pub fn save(&self) {
        let mut out = format!(
            "top={}\nglass={}\ncity={}\nweather={}\nstats={}\nmusic={}\ncolors={}\nanimations={}\nreplace={}\nwin_key={}\npreviews={}\nclipboard={}\nlevels={}\nupdates={}\n",
            self.top as u8, self.glass, self.city, self.weather as u8, self.stats as u8, self.music as u8, self.palette, self.animations as u8, self.replace as u8, self.win_key as u8, self.previews as u8, self.clipboard as u8, self.levels as u8, self.updates as u8
        );
        out += &format!("icon_size={}\nbar_height={}\nmenu_icon_size={}\nauto_hide={}\napps_left={}\n", self.icon, self.height, self.tile, self.auto_hide as u8, self.left as u8);
        for p in &self.pins {
            out += &format!("pin={p}\n");
        }
        let f = file();
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        let _ = std::fs::write(f, out);
    }
}

/// First run: start from the desktop apps already pinned to the Windows taskbar.
fn import_pins() -> Vec<Key> {
    let win = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let mut pins = vec![format!("{win}\\explorer.exe")];
    let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default())
        .join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Some(target) = resolve_lnk(&e.path()) else { continue };
        let low = target.to_lowercase();
        // Update.exe is a launcher stub (Discord etc.), not the app itself.
        if low.ends_with(".exe") && !low.ends_with("\\update.exe") && !pins.iter().any(|p| same(p, &target)) {
            pins.push(target);
        }
    }
    pins
}

fn resolve_lnk(path: &std::path::Path) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let f: IPersistFile = link.cast().ok()?;
        f.Load(PCWSTR(HSTRING::from(path).as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, &mut WIN32_FIND_DATAW::default(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0)?;
        (n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
    }
}

/// Remembers which app each window belongs to, so refreshes stay cheap.
#[derive(Default)]
pub struct KeyCache(HashMap<isize, Key>);

impl KeyCache {
    pub fn get(&mut self, h: HWND) -> Option<Key> {
        let id = h.0 as isize;
        if let Some(k) = self.0.get(&id) {
            return Some(k.clone());
        }
        let k = window_key(h)?;
        self.0.insert(id, k.clone());
        Some(k)
    }
    pub fn keep_only(&mut self, live: &[HWND]) {
        self.0.retain(|id, _| live.iter().any(|h| h.0 as isize == *id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photos_are_turned_upright() {
        // Stored 3 wide and 2 high, shown 2 wide and 3 high.
        let px = vec![1, 2, 3, 4, 5, 6];
        assert_eq!(turned(px.clone(), 2, 3, 6), [4, 1, 5, 2, 6, 3]); // a quarter clockwise
        assert_eq!(turned(px.clone(), 2, 3, 8), [3, 6, 2, 5, 1, 4]);
        assert_eq!(turned(px.clone(), 3, 2, 3), [6, 5, 4, 3, 2, 1]);
        assert_eq!(turned(px.clone(), 3, 2, 1), px);
        let head = b"\xFF\xD8\xFF\xE1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        assert_eq!(photo_turn(head), Some(6));
        for n in 0..head.len() - 8 {
            photo_turn(&head[..n]); // cut short: no crash
        }
        assert_eq!(photo_turn(b"\x89PNG"), None);
    }

    #[test]
    fn finds_the_program_behind_a_shortcut() {
        let plain = pin_for("app:Chrome", "C:\\Google\\chrome.exe", "");
        assert_eq!(plain.key, "C:\\Google\\chrome.exe");
        assert!(plain.covers("c:\\google\\Chrome.exe"));
        let web = pin_for("app:Chrome._crx_abc", "C:\\Google\\chrome_proxy.exe", "--app-id=abc");
        assert_eq!(web.key, "app:Chrome._crx_abc");
        assert!(!web.covers("C:\\Google\\chrome.exe"));
        let discord = pin_for("app:com.squirrel.Discord", "C:\\L\\Discord\\Update.exe", "--processStart Discord.exe");
        assert_eq!(discord.key, "app:com.squirrel.Discord");
        assert!(discord.covers("C:\\L\\Discord\\app-1.0.9\\Discord.exe"));
        assert!(!discord.covers("C:\\L\\Discord\\app-1.0.9\\Updater.exe"));
        assert!(!discord.covers("C:\\L\\DiscordCanary\\app-1.0.9\\Discord.exe"));
        let hub = Pin { key: "C:\\L\\Hub\\Hub.exe".into(), stub: None };
        assert!(hub.covers("C:\\L\\Hub\\app-3.1\\Hub.exe"));
        assert!(!hub.covers("C:\\L\\Other\\Hub.exe"));
        assert_eq!(pin_for("app:x", "C:\\a\\Update.exe", "").stub, None);
    }

    #[test]
    fn unread_numbers_come_from_the_title() {
        assert_eq!(unread("(3) Discord | #general"), 3);
        assert_eq!(unread("(99+) WhatsApp"), 99);
        assert_eq!(unread("Notes (3)"), 0);
        assert_eq!(unread("(draft) letter"), 0);
        assert_eq!(unread("Discord"), 0);
    }

    #[test]
    fn a_moved_version_is_found_again() {
        let dir = std::env::temp_dir().join("lightbar-version-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app-1.1")).unwrap();
        std::fs::write(dir.join("app-1.1\\Chat.exe"), "").unwrap();
        let old = dir.join("app-1.0\\Chat.exe").to_string_lossy().into_owned();
        assert_eq!(newest_version(&old), Some(old.replace("1.0", "1.1")));
        assert_eq!(newest_version("C:\\nothing\\x.exe"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picks_the_logo_without_a_plate() {
        let files = [
            "Square44x44Logo.scale-200.png",
            "Square44x44Logo.targetsize-48.png",
            "Square44x44Logo.targetsize-24_altform-unplated.png",
            "Square44x44Logo.targetsize-48_altform-unplated.png",
            "Square44x44Logo.targetsize-256_altform-unplated.png",
            "Square44x44Logo.targetsize-48_altform-unplated_contrast-white.png",
        ];
        let pick = |px| best_logo("Square44x44Logo.png", files.iter().map(|f| f.to_string()), px).unwrap();
        assert!(pick(24).contains("-24_"));
        assert!(pick(36).contains("-48_alt") && !pick(36).contains("contrast"));
        assert!(pick(400).contains("-256_"));
    }

    #[test]
    fn soft_edges_are_scaled_and_squares_rounded() {
        let i = Icon::from_pixels(1, 2, vec![0x80ffffff, 0]);
        assert_eq!(i.px[0], 0x80808080);
        let i = Icon::from_pixels(24, 24, vec![0xff0078d7; 576]);
        assert_eq!((i.px[0] >> 24, i.px[12 * 24 + 12]), (0, 0xff0078d7));
    }
}

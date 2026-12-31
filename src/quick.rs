//! Wi-Fi, Bluetooth, night light and screen brightness. All of it can take a
//! moment, so it happens on a thread that sleeps until there is something to do.
use std::sync::{
    atomic::{AtomicU32, Ordering::Relaxed},
    mpsc::{channel, Sender},
    OnceLock,
};

use windows::{
    core::{w, BSTR, PCWSTR},
    Devices::Radios::{Radio, RadioKind, RadioState},
    Win32::{
        Devices::Display::*,
        Foundation::*,
        Graphics::Gdi::*,
        Media::Audio::{eCapture, eCommunications, Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator},
        Networking::NetworkListManager::*,
        System::{Com::*, Power::*, Registry::*, Rpc::*, Variant::*, Wmi::*},
        UI::WindowsAndMessaging::*,
    },
};

/// What there is to show. `None` means this PC doesn't have it.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct State {
    pub network: Option<String>,
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub night: Option<bool>,
    pub brightness: Option<f32>,
    pub dark: Option<bool>,
    /// Keeping the PC from going to sleep.
    pub awake: Option<bool>,
    pub mic: Option<bool>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    Load,
    Wifi(bool),
    Bluetooth(bool),
    Night(bool),
    Brightness(f32),
    Dark(bool),
    Awake(bool),
    Mic(bool),
}

static SEND: OnceLock<Sender<Cmd>> = OnceLock::new();
/// The brightness we last asked for, to tell our own changes from others.
static ASKED: AtomicU32 = AtomicU32::new(1000);

pub fn send(c: Cmd) {
    if let Some(s) = SEND.get() {
        let _ = s.send(c);
    }
}

/// `loaded` brings a boxed `State`; `bright` the new percentage whenever the
/// brightness keys (or Windows) changed it.
pub fn start(bar: HWND, loaded: u32, bright: u32) {
    let (tx, rx) = channel();
    let _ = SEND.set(tx);
    let bar = bar.0 as isize;
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut awake = false;
        while let Ok(first) = rx.recv() {
            let mut todo = vec![first];
            todo.extend(rx.try_iter());
            // Dragging the slider sends many; only the last one matters.
            let last = todo.iter().rposition(|c| matches!(c, Cmd::Brightness(_)));
            let mut look = false;
            for (i, c) in todo.iter().enumerate() {
                match *c {
                    Cmd::Brightness(v) if Some(i) == last => {
                        ASKED.store((v * 100.0).round() as u32, Relaxed);
                        set_brightness(bar, v);
                    }
                    Cmd::Brightness(_) => {}
                    Cmd::Load => look = true,
                    Cmd::Wifi(on) => {
                        let _ = set_radio(RadioKind::WiFi, on);
                        look = true;
                    }
                    Cmd::Bluetooth(on) => {
                        let _ = set_radio(RadioKind::Bluetooth, on);
                        look = true;
                    }
                    Cmd::Dark(on) => {
                        set_dark(on);
                        look = true;
                    }
                    Cmd::Mic(on) => {
                        if let Some(m) = microphone() {
                            unsafe {
                                let _ = m.SetMute(!on, std::ptr::null());
                            }
                        }
                        look = true;
                    }
                    Cmd::Awake(on) => {
                        // Counts for as long as this thread lives.
                        let how = if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS };
                        unsafe {
                            SetThreadExecutionState(how);
                        }
                        awake = on;
                        look = true;
                    }
                    Cmd::Night(on) => {
                        set_night(on);
                        look = true;
                    }
                }
            }
            if look {
                let p = Box::into_raw(Box::new(State { awake: Some(awake), ..load(bar) }));
                unsafe {
                    if PostMessageW(Some(HWND(bar as _)), loaded, WPARAM(0), LPARAM(p as isize)).is_err() {
                        drop(Box::from_raw(p));
                    }
                }
            }
        }
    });
    // Only a built-in screen reports its brightness; elsewhere this ends at once.
    std::thread::spawn(move || {
        let _ = watch(bar, bright);
    });
}

fn load(bar: isize) -> State {
    State {
        network: network_name(),
        wifi: radio(RadioKind::WiFi).and_then(|r| r.State().ok()).map(|s| s == RadioState::On),
        bluetooth: radio(RadioKind::Bluetooth).and_then(|r| r.State().ok()).map(|s| s == RadioState::On),
        night: night_data().and_then(|d| is_night(&d)),
        brightness: brightness(bar),
        dark: Some(crate::theme::is_dark()),
        awake: None,
        mic: microphone().and_then(|m| unsafe { m.GetMute().ok() }).map(|m| !m.as_bool()),
    }
}

// ---------- dark mode and the microphone ----------

fn set_dark(on: bool) {
    let light = (!on) as u32;
    unsafe {
        for name in [w!("AppsUseLightTheme"), w!("SystemUsesLightTheme")] {
            let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_DWORD.0, Some(&light as *const _ as _), 4);
        }
        let what = w!("ImmersiveColorSet");
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(what.as_ptr() as isize), SMTO_ABORTIFHUNG, 200, None);
    }
}

fn microphone() -> Option<IAudioEndpointVolume> {
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        all.GetDefaultAudioEndpoint(eCapture, eCommunications).ok()?.Activate(CLSCTX_ALL, None).ok()
    }
}

// ---------- Wi-Fi and Bluetooth ----------

fn radio(kind: RadioKind) -> Option<Radio> {
    let all = Radio::GetRadiosAsync().ok()?.join().ok()?;
    (0..all.Size().ok()?).filter_map(|i| all.GetAt(i).ok()).find(|r| r.Kind() == Ok(kind))
}

fn set_radio(kind: RadioKind, on: bool) -> Option<()> {
    let _ = Radio::RequestAccessAsync().ok()?.join();
    radio(kind)?.SetStateAsync(if on { RadioState::On } else { RadioState::Off }).ok()?.join().ok()?;
    if on {
        // Give it a moment to find a network, so its name can be shown.
        std::thread::sleep(std::time::Duration::from_millis(900));
    }
    Some(())
}

/// The name of the network in use.
fn network_name() -> Option<String> {
    unsafe {
        let list: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL).ok()?;
        let all = list.GetNetworks(NLM_ENUM_NETWORK_CONNECTED).ok()?;
        let mut found = [None];
        all.Next(&mut found, None).ok()?;
        found[0].as_ref()?.GetName().ok().map(|n| n.to_string()).filter(|n| !n.is_empty())
    }
}

// ---------- night light ----------

const NIGHT: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\CloudStore\\Store\\DefaultAccount\\Current\\default$windows.data.bluelightreduction.bluelightreductionstate\\windows.data.bluelightreduction.bluelightreductionstate");

fn night_data() -> Option<Vec<u8>> {
    let (mut buf, mut n) = ([0u8; 256], 256u32);
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, NIGHT, w!("Data"), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr() as _), Some(&mut n)) };
    (r == ERROR_SUCCESS).then(|| buf[..n as usize].to_vec())
}

/// Windows has no official switch for this. It keeps the state in a small blob,
/// so be strict: anything that doesn't look exactly as expected is left alone.
fn is_night(d: &[u8]) -> Option<bool> {
    let known = d.len() > 26
        && d.len() < 80
        && d[..10] == [0x43, 0x42, 1, 0, 0x0A, 2, 1, 0, 0x2A, 6]
        && d[15..18] == [0x2A, 0x2B, 0x0E]
        && d[19..23] == [0x43, 0x42, 1, 0];
    match (known, d.get(18)?, &d.get(23..25)?) {
        (true, 0x15, [0x10, 0]) => Some(true),
        (true, 0x13, [0xD0, _]) => Some(false),
        _ => None,
    }
}

/// The same blob with night light switched the other way.
fn flipped(d: &[u8]) -> Option<Vec<u8>> {
    let mut new = d.to_vec();
    if is_night(d)? {
        new.drain(23..25);
        new[18] = 0x13;
    } else {
        new.splice(23..23, [0x10, 0]);
        new[18] = 0x15;
    }
    // Windows only looks when the time stamp is newer.
    let i = (10..14).find(|i| new[*i] != 0xFF)?;
    new[i] += 1;
    Some(new)
}

fn set_night(on: bool) {
    let Some(d) = night_data().filter(|d| is_night(d) == Some(!on)) else { return };
    if let Some(new) = flipped(&d) {
        unsafe {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, NIGHT, w!("Data"), REG_BINARY.0, Some(new.as_ptr() as _), new.len() as u32);
        }
    }
}

// ---------- brightness ----------

/// Built-in screens go through WMI, separate monitors through their own cable.
fn brightness(bar: isize) -> Option<f32> {
    built_in().ok().or_else(|| monitors(bar, |m, low, now, high| Some((now - low) as f32 / (high - low) as f32).filter(|_| !m.is_invalid())))
}

fn set_brightness(bar: isize, v: f32) {
    let v = v.clamp(0.0, 1.0);
    if set_built_in((v * 100.0).round() as u8).is_err() {
        monitors(bar, |m, low, _, high| unsafe {
            SetMonitorBrightness(m, low + ((high - low) as f32 * v).round() as u32);
            None::<()>
        });
    }
}

/// Go through the monitors the bar is on, until `f` has an answer.
fn monitors<R>(bar: isize, f: impl Fn(HANDLE, u32, u32, u32) -> Option<R>) -> Option<R> {
    unsafe {
        let screen = MonitorFromWindow(HWND(bar as _), MONITOR_DEFAULTTOPRIMARY);
        let mut n = 0;
        GetNumberOfPhysicalMonitorsFromHMONITOR(screen, &mut n).ok()?;
        let mut all = vec![PHYSICAL_MONITOR::default(); n as usize];
        GetPhysicalMonitorsFromHMONITOR(screen, &mut all).ok()?;
        let found = all.iter().find_map(|m| {
            let (h, mut low, mut now, mut high) = (m.hPhysicalMonitor, 0, 0, 0);
            (GetMonitorBrightness(h, &mut low, &mut now, &mut high) != 0 && high > low).then_some(())?;
            f(h, low, now.clamp(low, high), high)
        });
        let _ = DestroyPhysicalMonitors(&all);
        found
    }
}

const NOW: WBEM_GENERIC_FLAG_TYPE = WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);

fn wmi() -> windows::core::Result<IWbemServices> {
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let none = BSTR::new();
        let s = locator.ConnectServer(&BSTR::from("ROOT\\WMI"), &none, &none, &none, 0, &none, None)?;
        CoSetProxyBlanket(&s, RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE, None, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE)?;
        Ok(s)
    }
}

/// The first result of a query, waiting `ms` at most (-1 = for ever).
fn next(all: &IEnumWbemClassObject, ms: i32) -> windows::core::Result<IWbemClassObject> {
    let (mut found, mut n) = ([None], 0);
    unsafe { all.Next(ms, &mut found, &mut n).ok()? };
    found[0].take().ok_or_else(|| E_FAIL.into())
}

fn first(s: &IWbemServices, query: &str) -> windows::core::Result<IWbemClassObject> {
    next(&unsafe { s.ExecQuery(&BSTR::from("WQL"), &BSTR::from(query), NOW, None)? }, 3000)
}

fn number(o: &IWbemClassObject, name: PCWSTR) -> windows::core::Result<u8> {
    unsafe {
        let mut v = VARIANT::default();
        o.Get(name, 0, &mut v, None, None)?;
        let v = &v.Anonymous.Anonymous;
        if v.vt == VT_UI1 { Ok(v.Anonymous.bVal) } else { Err(E_FAIL.into()) }
    }
}

fn built_in() -> windows::core::Result<f32> {
    let o = first(&wmi()?, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE")?;
    Ok(number(&o, w!("CurrentBrightness"))? as f32 / 100.0)
}

fn set_built_in(percent: u8) -> windows::core::Result<()> {
    unsafe {
        let s = wmi()?;
        let screen = first(&s, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active=TRUE")?;
        let mut path = VARIANT::default();
        screen.Get(w!("__PATH"), 0, &mut path, None, None)?;
        if path.Anonymous.Anonymous.vt != VT_BSTR {
            return Err(E_FAIL.into());
        }
        let path: BSTR = (*path.Anonymous.Anonymous.Anonymous.bstrVal).clone();

        let (mut class, mut input) = (None, None);
        s.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None)?;
        let class: IWbemClassObject = class.ok_or(E_FAIL)?;
        class.GetMethod(w!("WmiSetBrightness"), 0, &mut input, std::ptr::null_mut())?;
        let input = input.ok_or(E_FAIL)?.SpawnInstance(0)?;
        input.Put(w!("Timeout"), 0, &VARIANT::from(0i32), 0)?;
        input.Put(w!("Brightness"), 0, &VARIANT::from(percent), 0)?;
        s.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &input, None, None)
    }
}

/// Wait for brightness changes and pass them on.
fn watch(bar: isize, msg: u32) -> windows::core::Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        built_in()?; // nothing to wait for without such a screen
        let events = wmi()?.ExecNotificationQuery(&BSTR::from("WQL"), &BSTR::from("SELECT * FROM WmiMonitorBrightnessEvent"), NOW, None)?;
        loop {
            let v = number(&next(&events, WBEM_INFINITE)?, w!("Brightness"))? as u32;
            // Our own slider causes these too.
            if ASKED.swap(1000, Relaxed).abs_diff(v) > 1 {
                PostMessageW(Some(HWND(bar as _)), msg, WPARAM(v as usize), LPARAM(0))?;
            }
        }
    }
}

/// Open a page of Windows' settings.
pub fn open_settings(page: &str) {
    crate::apps::launch(&format!("ms-settings:{page}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn night_light_blob_flips_both_ways_and_refuses_the_unknown() {
        let on = [
            0x43, 0x42, 1, 0, 0x0A, 2, 1, 0, 0x2A, 6, 0x9C, 0xCE, 0x9A, 0xA6, 6, 0x2A, 0x2B, 0x0E, 0x15, 0x43, 0x42, 1, 0, 0x10, 0, 0xD0, 0x0A, 2, 0xC6, 0x14, 0xF9, 0x9F,
            0xBE, 0xBB, 0x8D, 0xE2, 0xF0, 0xEC, 1, 0, 0, 0, 0,
        ];
        assert_eq!(is_night(&on), Some(true));
        let off = flipped(&on).unwrap();
        assert_eq!((off.len(), off[18], off[10], &off[19..26]), (41, 0x13, 0x9D, &[0x43, 0x42, 1, 0, 0xD0, 0x0A, 2][..]));
        assert_eq!(is_night(&off), Some(false));
        let mut again = flipped(&off).unwrap();
        assert_eq!(again[10], 0x9E); // newer each time
        again[10] = 0x9C;
        assert_eq!(again, on);
        for i in [0, 9, 16, 18, 21, 23] {
            let mut odd = on;
            odd[i] ^= 0x40;
            assert_eq!(flipped(&odd), None);
        }
        assert_eq!(flipped(&on[..20]), None);
        assert_eq!(flipped(&[]), None);
    }
}

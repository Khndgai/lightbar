//! Whether the PC is online and how, and the keyboard language.
use std::ffi::c_void;
use windows::Win32::{
    Foundation::*,
    Globalization::*,
    NetworkManagement::IpHelper::*,
    Networking::WinSock::AF_UNSPEC,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, PartialEq)]
pub enum Network {
    Offline,
    Wifi,
    Cable,
    Other,
}

impl Network {
    pub fn now() -> Self {
        let mut row = MIB_IF_ROW2::default();
        unsafe {
            // Which connection would be used to reach the internet?
            if GetBestInterface(u32::from_ne_bytes([1, 1, 1, 1]), &mut row.InterfaceIndex) != 0 || GetIfEntry2(&mut row) != NO_ERROR {
                return Network::Offline;
            }
        }
        match row.Type {
            IF_TYPE_IEEE80211 => Network::Wifi,
            IF_TYPE_ETHERNET_CSMACD => Network::Cable,
            _ => Network::Other, // a VPN, for example
        }
    }

    pub fn glyph(self) -> u32 {
        match self {
            Network::Offline => 0xF384,
            Network::Wifi => 0xE701,
            Network::Cable => 0xE839,
            Network::Other => 0xE774,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Network::Offline => "Not connected",
            Network::Wifi => "Wi-Fi",
            Network::Cable => "Ethernet",
            Network::Other => "Connected",
        }
    }
}

/// Posts `NOTIFY` to the window whenever a connection changes.
pub fn watch<const NOTIFY: u32>(hwnd: HWND) {
    unsafe extern "system" fn changed<const NOTIFY: u32>(hwnd: *const c_void, _: *const MIB_IPINTERFACE_ROW, _: MIB_NOTIFICATION_TYPE) {
        let _ = PostMessageW(Some(HWND(hwnd as _)), NOTIFY, WPARAM(0), LPARAM(0));
    }
    let mut handle = HANDLE::default();
    unsafe {
        let _ = NotifyIpInterfaceChange(AF_UNSPEC, Some(changed::<NOTIFY>), Some(hwnd.0 as _), false, &mut handle);
    }
}

/// Such as "ENG", or None when only one keyboard language is set up.
pub fn language() -> Option<String> {
    unsafe {
        if GetKeyboardLayoutList(None) < 2 {
            return None;
        }
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let layout = GetKeyboardLayout(thread).0 as usize as u32 & 0xffff;
        let mut buf = [0u16; 16];
        let n = GetLocaleInfoW(layout, LOCALE_SABBREVLANGNAME, Some(&mut buf));
        (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
    }
}

//! Master volume. Windows calls us when it changes, so nothing is polled.
use windows::{
    core::{implement, Interface, PCWSTR},
    Win32::{
        Foundation::*,
        Media::Audio::{Endpoints::*, *},
        System::Com::*,
        UI::WindowsAndMessaging::PostMessageW,
    },
};

#[implement(IAudioEndpointVolumeCallback, IMMNotificationClient)]
struct Events {
    hwnd: isize,
    changed: u32,
    device: u32,
}

impl Events_Impl {
    fn post(&self, msg: u32) {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

impl IAudioEndpointVolumeCallback_Impl for Events_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        self.post(self.changed);
        Ok(())
    }
}

impl IMMNotificationClient_Impl for Events_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> windows::core::Result<()> {
        if flow == eRender && role == eMultimedia {
            self.post(self.device);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &windows::Win32::Foundation::PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

pub struct Audio {
    devices: IMMDeviceEnumerator,
    events: IAudioEndpointVolumeCallback,
    volume: Option<IAudioEndpointVolume>,
}

impl Audio {
    pub fn new(hwnd: HWND, changed: u32, device: u32) -> Option<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let make = || Events { hwnd: hwnd.0 as isize, changed, device };
            let watch: IMMNotificationClient = make().into();
            let _ = devices.RegisterEndpointNotificationCallback(&watch);
            std::mem::forget(watch); // lives as long as the program
            let mut a = Audio { devices, events: make().into(), volume: None };
            a.reconnect();
            Some(a)
        }
    }
    /// Follow the current default output device.
    pub fn reconnect(&mut self) {
        unsafe {
            if let Some(v) = self.volume.take() {
                let _ = v.UnregisterControlChangeNotify(&self.events);
            }
            self.volume = self
                .devices
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None))
                .ok();
            if let Some(v) = &self.volume {
                let _ = v.RegisterControlChangeNotify(&self.events);
            }
        }
    }
    /// (percent, muted)
    pub fn get(&self) -> Option<(u32, bool)> {
        unsafe {
            let v = self.volume.as_ref()?;
            let p = (v.GetMasterVolumeLevelScalar().ok()? * 100.0).round() as u32;
            Some((p, v.GetMute().ok()?.as_bool()))
        }
    }
    pub fn step(&self, delta: i32) {
        if let (Some(v), Some((p, _))) = (&self.volume, self.get()) {
            let p = (p as i32 + delta).clamp(0, 100);
            unsafe {
                let _ = v.SetMasterVolumeLevelScalar(p as f32 / 100.0, std::ptr::null());
            }
        }
    }
    pub fn set(&self, level: f32) {
        if let Some(v) = &self.volume {
            unsafe {
                let _ = v.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null());
            }
        }
    }
    pub fn toggle_mute(&self) {
        if let (Some(v), Some((_, m))) = (&self.volume, self.get()) {
            unsafe {
                let _ = v.SetMute(!m, std::ptr::null());
            }
        }
    }
}

// ---------- the mixer ----------

/// One app that can make sound, or the PC as a whole.
pub struct Channel {
    /// Empty for the whole PC, "system" for Windows' own sounds.
    pub key: String,
    pub level: f32,
    pub muted: bool,
    parts: Vec<ISimpleAudioVolume>,
}

pub struct Output {
    id: String,
    pub name: String,
    pub chosen: bool,
}

pub struct Mixer {
    pub channels: Vec<Channel>, // the first is the whole PC
    pub outputs: Vec<Output>,
    main: IAudioEndpointVolume,
}

const NAME: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

impl Mixer {
    pub fn load() -> windows::core::Result<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            let main: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            let mut channels = vec![Channel {
                key: String::new(),
                level: main.GetMasterVolumeLevelScalar()?,
                muted: main.GetMute()?.as_bool(),
                parts: vec![],
            }];
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let all = manager.GetSessionEnumerator()?;
            for i in 0..all.GetCount()? {
                let Some((key, volume)) = session(&all, i) else { continue };
                // An app can have several sounds going; show it once.
                if let Some(c) = channels.iter_mut().skip(1).find(|c| crate::apps::same(&c.key, &key)) {
                    c.parts.push(volume);
                } else {
                    let level = volume.GetMasterVolume().unwrap_or(1.0);
                    let muted = volume.GetMute().is_ok_and(|m| m.as_bool());
                    channels.push(Channel { key, level, muted, parts: vec![volume] });
                }
            }
            channels[1..].sort_by_key(|c| (c.key == "system", crate::apps::short_name(&c.key).to_lowercase()));
            channels.truncate(9);

            let current = text(device.GetId()?);
            let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let outputs = (0..list.GetCount()?)
                .filter_map(|i| {
                    let d = list.Item(i).ok()?;
                    let id = text(d.GetId().ok()?);
                    let name = d.OpenPropertyStore(STGM_READ).ok()?.GetValue(&NAME).ok()?.to_string();
                    Some(Output { chosen: id == current, id, name })
                })
                .take(6)
                .collect();
            Ok(Mixer { channels, outputs, main })
        }
    }

    pub fn set_level(&mut self, i: usize, level: f32) {
        let Some(c) = self.channels.get_mut(i) else { return };
        c.level = level.clamp(0.0, 1.0);
        unsafe {
            if i == 0 {
                let _ = self.main.SetMasterVolumeLevelScalar(c.level, std::ptr::null());
            }
            for p in &c.parts {
                let _ = p.SetMasterVolume(c.level, std::ptr::null());
            }
        }
    }

    pub fn toggle_mute(&mut self, i: usize) {
        let Some(c) = self.channels.get_mut(i) else { return };
        c.muted = !c.muted;
        unsafe {
            if i == 0 {
                let _ = self.main.SetMute(c.muted, std::ptr::null());
            }
            for p in &c.parts {
                let _ = p.SetMute(c.muted, std::ptr::null());
            }
        }
    }

    /// Send all sound to another output, such as headphones.
    pub fn choose_output(&self, i: usize) {
        if let Some(o) = self.outputs.get(i) {
            let _ = set_default(&o.id);
        }
    }
}

unsafe fn text(p: windows::core::PWSTR) -> String {
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as _));
    s
}

unsafe fn session(all: &IAudioSessionEnumerator, i: i32) -> Option<(String, ISimpleAudioVolume)> {
    let s: IAudioSessionControl2 = all.GetSession(i).ok()?.cast().ok()?;
    if s.GetState().ok()? == AudioSessionStateExpired {
        return None;
    }
    let key = if s.IsSystemSoundsSession() == S_OK { "system".into() } else { crate::apps::process_key(s.GetProcessId().ok()?)? };
    Some((key, s.cast().ok()?))
}

/// Windows has no official way for programs to change the default output, but
/// this interface has been the same since Windows 7 and most volume tools use it.
fn set_default(id: &str) -> windows::core::Result<()> {
    use windows::core::{IUnknown, GUID, HRESULT};
    const CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const POLICY: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
    const SET_DEFAULT_ENDPOINT: usize = 13; // its place in the interface's table
    let id = windows::core::HSTRING::from(id);
    unsafe {
        let any: IUnknown = CoCreateInstance(&CLIENT, None, CLSCTX_ALL)?;
        let mut p = std::ptr::null_mut();
        any.query(&POLICY, &mut p).ok()?;
        let table = *(p as *const *const usize);
        let set: unsafe extern "system" fn(*mut std::ffi::c_void, PCWSTR, ERole) -> HRESULT = std::mem::transmute(*table.add(SET_DEFAULT_ENDPOINT));
        let mut result = Ok(());
        for role in [eConsole, eMultimedia, eCommunications] {
            result = set(p, PCWSTR(id.as_ptr()), role).ok().and(result);
        }
        let release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 = std::mem::transmute(*table.add(2));
        release(p);
        result
    }
}

//! Fetching a page or a file over HTTPS.
use std::ffi::c_void;
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::Networking::WinHttp::*,
};

struct Handle(*mut c_void);
impl Handle {
    fn new(h: *mut c_void) -> Option<Self> {
        (!h.is_null()).then_some(Handle(h))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// What is at this address, or None after any problem: no internet, an error
/// page, or more than `most` bytes. Port 443 is encrypted, others are not.
pub fn get(host: PCWSTR, port: u16, path: &str, most: usize) -> Option<Vec<u8>> {
    unsafe {
        let s = Handle::new(WinHttpOpen(w!("LightBar"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0))?;
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 10_000, 10_000);
        let c = Handle::new(WinHttpConnect(s.0, host, port, 0))?;
        let how = if port == 443 { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let r = Handle::new(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(path), None, None, std::ptr::null(), how))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0).ok()?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).ok()?;
        let (mut status, mut size) = (0u32, 4u32);
        let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        WinHttpQueryHeaders(r.0, what, None, Some(&mut status as *mut u32 as _), &mut size, std::ptr::null_mut()).ok()?;
        if status != 200 {
            return None;
        }
        let mut body = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let mut n = 0;
            WinHttpReadData(r.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n).ok()?;
            if n == 0 {
                return Some(body);
            }
            body.extend_from_slice(&buf[..n as usize]);
            if body.len() > most {
                return None;
            }
        }
    }
}

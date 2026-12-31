//! Dragging files over the bar: hold them over an app to bring it to the front,
//! drop them on an app to open them with it, or next to the apps to keep them
//! on the bar.
use windows::{
    core::{implement, Ref},
    Win32::{
        Foundation::*,
        System::{Com::*, Ole::*, SystemServices::MODIFIERKEYS_FLAGS},
        UI::Shell::{DragQueryFileW, HDROP},
    },
};

#[implement(IDropTarget)]
struct Target {
    /// The line at the edge, which also brings back a hidden bar.
    edge: bool,
}

const FILES: FORMATETC = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };

fn files(data: &IDataObject) -> Vec<String> {
    let mut out = vec![];
    unsafe {
        let Ok(mut m) = data.GetData(&FILES) else { return out };
        let h = HDROP(m.u.hGlobal.0);
        for i in 0..DragQueryFileW(h, u32::MAX, None).min(50) {
            let mut buf = vec![0u16; DragQueryFileW(h, i, None) as usize + 1];
            let n = DragQueryFileW(h, i, Some(&mut buf)) as usize;
            out.push(String::from_utf16_lossy(&buf[..n]));
        }
        ReleaseStgMedium(&mut m);
    }
    out
}

impl Target_Impl {
    fn over(&self, pt: &POINTL, effect: *mut DROPEFFECT) {
        if self.edge {
            crate::reveal();
        }
        let fits = crate::drag_over(pt.x, pt.y);
        unsafe {
            // Never "move": the file stays where it is.
            *effect = if fits { *effect & DROPEFFECT_LINK | *effect & DROPEFFECT_COPY } else { DROPEFFECT_NONE };
            if effect.read().contains(DROPEFFECT_LINK) {
                *effect = DROPEFFECT_LINK;
            }
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        crate::drag_began(data.as_ref().is_some_and(|d| unsafe { d.QueryGetData(&FILES) } == S_OK));
        self.over(pt, effect);
        Ok(())
    }
    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        self.over(pt, effect);
        Ok(())
    }
    fn DragLeave(&self) -> windows::core::Result<()> {
        crate::drag_ended();
        Ok(())
    }
    fn Drop(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
        self.over(pt, effect);
        let fits = unsafe { *effect } != DROPEFFECT_NONE;
        crate::drag_ended();
        if let (true, Some(d)) = (fits, data.as_ref()) {
            crate::dropped(pt.x, pt.y, files(d));
        }
        Ok(())
    }
}

pub fn accept(hwnd: HWND, edge: bool) {
    let target: IDropTarget = Target { edge }.into();
    unsafe {
        let _ = RegisterDragDrop(hwnd, &target);
    }
}

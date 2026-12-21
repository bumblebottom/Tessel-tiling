//! Window-server queries (SkyLight). All read-only, so they work with SIP on.
use crate::cf::{self, Cf};
use crate::ffi::*;
use std::sync::OnceLock;

pub fn cid() -> Cid {
    static CID: OnceLock<Cid> = OnceLock::new();
    *CID.get_or_init(|| unsafe { SLSMainConnectionID() })
}

#[derive(Clone, Debug)]
pub struct Space {
    pub id: u64,
    /// Mission Control "Desktop N" number (user spaces only, 1-based, across displays).
    pub desktop: Option<usize>,
    pub is_current: bool,
}

pub fn spaces() -> Vec<Space> {
    let mut out = vec![];
    let Some(displays) = Cf::own(unsafe { SLSCopyManagedDisplaySpaces(cid()) }) else {
        return out;
    };
    let mut desktop = 0usize;
    for d in cf::array_items(displays.0) {
        let current = cf::dict_get_str(d, "Current Space");
        let current_id =
            cf::number_i64(cf::dict_get_str(current, "ManagedSpaceID")).unwrap_or(-1) as u64;
        for s in cf::array_items(cf::dict_get_str(d, "Spaces")) {
            let id = cf::number_i64(cf::dict_get_str(s, "ManagedSpaceID")).unwrap_or(0) as u64;
            let ty = cf::number_i64(cf::dict_get_str(s, "type")).unwrap_or(0);
            let desk = if ty == 0 {
                desktop += 1;
                Some(desktop)
            } else {
                None
            };
            out.push(Space {
                id,
                desktop: desk,
                is_current: id == current_id,
            });
        }
    }
    out
}

/// Visible (on-screen-capable, not minimized, not ordered out) top-level normal-level
/// windows on a space, front to back. Same filter yabai uses, plus the level check.
pub fn space_windows(sid: u64) -> Vec<CGWindowID> {
    let mut out = vec![];
    unsafe {
        let spaces = cf::array(&[cf::num_i64(sid as i64)]);
        let mut set_tags: u64 = 0;
        let mut clear_tags: u64 = 0;
        let Some(list) = Cf::own(SLSCopyWindowsWithOptionsAndTags(
            cid(),
            0,
            spaces.0,
            0x2,
            &mut set_tags,
            &mut clear_tags,
        )) else {
            return out;
        };
        let count = CFArrayGetCount(list.0);
        if count <= 0 {
            return out;
        }
        let Some(query) = Cf::own(SLSWindowQueryWindows(cid(), list.0, count as i32)) else {
            return out;
        };
        let Some(it) = Cf::own(SLSWindowQueryResultCopyWindows(query.0)) else {
            return out;
        };
        while SLSWindowIteratorAdvance(it.0) != 0 {
            let tags = SLSWindowIteratorGetTags(it.0);
            let attributes = SLSWindowIteratorGetAttributes(it.0);
            let parent = SLSWindowIteratorGetParentID(it.0);
            let wid = SLSWindowIteratorGetWindowID(it.0);
            let level = SLSWindowIteratorGetLevel(it.0);
            if parent == 0
                && level == 0 // normal windows; skips menu extras, panels, overlays
                && ((attributes & 0x2) != 0 || (tags & 0x0400_0000_0000_0000) != 0)
                && ((tags & 0x1) != 0 || ((tags & 0x2) != 0 && (tags & 0x8000_0000) != 0))
            {
                out.push(wid);
            }
        }
    }
    out
}

pub fn window_bounds(wid: CGWindowID) -> Option<CGRect> {
    let mut r = CGRect::default();
    let err = unsafe { SLSGetWindowBounds(cid(), wid, &mut r) };
    (err == 0).then_some(r)
}

pub fn window_pid(wid: CGWindowID) -> Option<i32> {
    unsafe {
        let mut owner: Cid = 0;
        if SLSGetWindowOwner(cid(), wid, &mut owner) != 0 {
            return None;
        }
        let mut pid = 0;
        if SLSConnectionGetPID(owner, &mut pid) != 0 {
            return None;
        }
        Some(pid)
    }
}

pub fn psn(pid: i32) -> Option<ProcessSerialNumber> {
    let mut p = ProcessSerialNumber::default();
    (unsafe { GetProcessForPID(pid, &mut p) } == 0).then_some(p)
}

/// Make `wid` the key window of its app (does not order it front).
fn make_key_window(p: &ProcessSerialNumber, wid: CGWindowID) {
    let mut bytes = [0u8; 0xf8];
    bytes[0x04] = 0xf8;
    bytes[0x3a] = 0x10;
    bytes[0x3c..0x40].copy_from_slice(&wid.to_ne_bytes());
    for b in &mut bytes[0x20..0x30] {
        *b = 0xff;
    }
    bytes[0x08] = 0x01;
    unsafe { SLPSPostEventRecordTo(p, bytes.as_ptr()) };
    bytes[0x08] = 0x02;
    unsafe { SLPSPostEventRecordTo(p, bytes.as_ptr()) };
}

/// Bring a window's app to the front and make that window key, without the
/// "cooperative activation" refusal that NSRunningApplication gets from a daemon.
pub fn focus_window(pid: i32, wid: CGWindowID) {
    let Some(p) = psn(pid) else { return };
    unsafe { _SLPSSetFrontProcessWithOptions(&p, wid, 0x200) };
    make_key_window(&p, wid);
}

/// Frontmost app's pid, straight from the window server (no IPC into the app itself).
pub fn front_pid() -> Option<i32> {
    let mut p = ProcessSerialNumber::default();
    let mut pid = 0;
    unsafe {
        if _SLPSGetFrontProcess(&mut p) != 0 || GetProcessPID(&p, &mut pid) != 0 {
            return None;
        }
    }
    (pid > 0).then_some(pid)
}

pub fn mouse_location() -> CGPoint {
    unsafe {
        match Cf::own(CGEventCreate(std::ptr::null())) {
            Some(e) => CGEventGetLocation(e.0),
            None => CGPoint::default(),
        }
    }
}

/// Topmost window under a screen point (any layer: menus and the Dock count too).
pub fn window_at(p: CGPoint) -> Option<CGWindowID> {
    let mut wp = CGPoint::default();
    let mut wid: u32 = 0;
    let mut wcid: Cid = 0;
    let err = unsafe { SLSFindWindowAndOwner(cid(), 0, 1, 0, &p, &mut wp, &mut wid, &mut wcid) };
    (err == 0 && wid != 0).then_some(wid)
}

fn post_focus_event(psn: &ProcessSerialNumber, wid: CGWindowID, kind: u8) {
    let mut bytes = [0u8; 0xf8];
    bytes[0x04] = 0xf8;
    bytes[0x08] = 0x0d;
    bytes[0x8a] = kind;
    bytes[0x3c..0x40].copy_from_slice(&wid.to_ne_bytes());
    unsafe { SLPSPostEventRecordTo(psn, bytes.as_ptr()) };
}

/// Focus without raising (focus follows mouse). Same event sequence as yabai's autofocus.
pub fn focus_without_raise(pid: i32, wid: CGWindowID, current: Option<(i32, CGWindowID)>) {
    let Some(p) = psn(pid) else { return };
    if let Some((cpid, cwid)) = current {
        if cpid == pid {
            // same app: tell it the old window lost focus and the new one gained it
            post_focus_event(&p, cwid, 0x02);
            std::thread::sleep(std::time::Duration::from_millis(10));
            post_focus_event(&p, wid, 0x01);
        }
    }
    unsafe { _SLPSSetFrontProcessWithOptions(&p, wid, 0x400) };
    make_key_window(&p, wid);
}

/// Is a menu (or other pop-up above normal windows) open? Focus must not move then.
pub fn popup_open() -> bool {
    let opt = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let Some(list) = Cf::own(unsafe { CGWindowListCopyWindowInfo(opt, 0) }) else {
        return false;
    };
    for d in cf::array_items(list.0) {
        unsafe {
            let layer = cf::number_i64(cf::dict_get(d, kCGWindowLayer)).unwrap_or(0);
            if !(101..1000).contains(&layer) {
                continue;
            }
            let alpha = cf::number_f64(cf::dict_get(d, kCGWindowAlpha)).unwrap_or(1.0);
            if alpha <= 0.0 {
                continue;
            }
            let owner = cf::to_string(cf::dict_get(d, kCGWindowOwnerName)).unwrap_or_default();
            if owner != "Window Server" {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    InFront,
    Behind,
    Missing,
}

/// Relative z-order of `a` and `b` on screen.
fn order_vs(a: CGWindowID, b: CGWindowID) -> Order {
    let opt = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let Some(list) = Cf::own(unsafe { CGWindowListCopyWindowInfo(opt, 0) }) else {
        return Order::Missing;
    };
    let (mut pos_a, mut pos_b) = (None, None);
    for (i, d) in cf::array_items(list.0).into_iter().enumerate() {
        let id = unsafe { cf::number_i64(cf::dict_get(d, kCGWindowNumber)) }.unwrap_or(-1);
        if id == i64::from(a) {
            pos_a = Some(i);
            if pos_b.is_some() {
                break;
            }
        } else if id == i64::from(b) {
            pos_b = Some(i);
            if pos_a.is_some() {
                break;
            }
        }
    }
    match (pos_a, pos_b) {
        (Some(pa), Some(pb)) => {
            if pa < pb {
                Order::InFront
            } else {
                Order::Behind
            }
        }
        _ => Order::Missing,
    }
}

/// Bring `wid` (of app `pid`) in front of `over`, then give keyboard focus back to `back`
/// without raising it (unless `still_current()` became false while waiting). An app orders
/// its window front itself, shortly after it's activated and raised: focus goes back once
/// that has happened (or after 300 ms).
pub fn lift(
    pid: i32,
    wid: CGWindowID,
    el: &crate::cf::Cf,
    over: CGWindowID,
    back: Option<(i32, CGWindowID)>,
    still_current: impl Fn() -> bool,
) {
    focus_window(pid, wid);
    crate::ax::perform(el, "AXRaise");
    let Some((bpid, bwid)) = back.filter(|b| b.1 != wid) else {
        return;
    };
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        if !still_current() || order_vs(wid, over) != Order::Behind {
            break;
        }
    }
    if still_current() {
        focus_without_raise(bpid, bwid, Some((pid, wid)));
    }
}

/// Make an app frontmost without bringing any of its windows forward (an empty
/// workspace: keys must not go to a window parked in a corner).
pub fn activate_without_windows(pid: i32) {
    let Some(p) = psn(pid) else { return };
    unsafe { _SLPSSetFrontProcessWithOptions(&p, 0, 0x400) };
}

/// Both mouse buttons' state, from the window server.
pub fn mouse_button_down() -> bool {
    // kCGEventSourceStateCombinedSessionState = 0; left = 0, right = 1
    unsafe { CGEventSourceButtonState(0, 0) != 0 || CGEventSourceButtonState(0, 1) != 0 }
}

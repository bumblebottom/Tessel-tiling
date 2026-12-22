//! Accessibility API wrappers. Every call is IPC into the target app, so each element
//! gets a short timeout, and an app that times out is skipped for a while (a hung app
//! must never stall the window manager).
use crate::cf::{self, Cf};
use crate::ffi::*;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;

pub const AX_TIMEOUT: f32 = 0.25;

/// pid -> (skip it until, consecutive strikes)
static SLOW: Mutex<Option<HashMap<i32, (f64, u32)>>> = Mutex::new(None);

pub fn now() -> f64 {
    unsafe { CFAbsoluteTimeGetCurrent() }
}

/// An app timed out. Skip it briefly (busy with an animation: back within a second);
/// if it keeps timing out right after each pause, back off up to 8 s (hung).
pub fn mark_slow(pid: i32) {
    let t = now();
    let mut g = SLOW.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    let (until, strikes) = m.get(&pid).copied().unwrap_or((0.0, 0));
    if t < until {
        return;
    }
    let strikes = if t - until < 2.0 {
        (strikes + 1).min(4)
    } else {
        0
    };
    let pause = 0.5 * f64::from(1u32 << strikes);
    m.insert(pid, (t + pause, strikes));
    if strikes == 4 {
        crate::log(format!(
            "app {pid} not responding; skipping it for {pause} s"
        ));
    }
}

pub fn is_slow(pid: i32) -> bool {
    SLOW.lock()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(&pid))
        .is_some_and(|&(until, _)| now() < until)
}

pub fn forget_slow(pid: i32) {
    if let Some(m) = SLOW.lock().unwrap().as_mut() {
        m.remove(&pid);
    }
}

pub fn trusted(prompt: bool) -> bool {
    unsafe {
        if !prompt {
            return AXIsProcessTrusted() != 0;
        }
        extern "C" {
            static kAXTrustedCheckOptionPrompt: CFStringRef;
            fn CFDictionaryCreate(
                a: CFTypeRef,
                k: *const CFTypeRef,
                v: *const CFTypeRef,
                n: CFIndex,
                kc: *const c_void,
                vc: *const c_void,
            ) -> CFTypeRef;
            static kCFTypeDictionaryKeyCallBacks: u8;
            static kCFTypeDictionaryValueCallBacks: u8;
        }
        let k = [kAXTrustedCheckOptionPrompt];
        let v = [kCFBooleanTrue];
        let d = Cf::own(CFDictionaryCreate(
            ptr::null(),
            k.as_ptr(),
            v.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
        ));
        AXIsProcessTrustedWithOptions(d.as_ref().map(|d| d.0).unwrap_or(ptr::null())) != 0
    }
}

pub fn set_global_timeout() {
    unsafe {
        let sw = Cf(AXUIElementCreateSystemWide());
        AXUIElementSetMessagingTimeout(sw.0, AX_TIMEOUT);
    }
}

pub fn app(pid: i32) -> Cf {
    let a = Cf(unsafe { AXUIElementCreateApplication(pid) });
    unsafe { AXUIElementSetMessagingTimeout(a.0, AX_TIMEOUT) };
    a
}

fn check(el: &Cf, err: AXError) -> AXError {
    if err == kAXErrorCannotComplete {
        let mut pid = 0;
        if unsafe { AXUIElementGetPid(el.0, &mut pid) } == kAXErrorSuccess && pid > 0 {
            mark_slow(pid);
        }
    }
    err
}

pub fn attr_result(el: &Cf, name: &str) -> Result<Cf, AXError> {
    let n = cf::string(name);
    let mut out: CFTypeRef = ptr::null();
    let err = check(el, unsafe {
        AXUIElementCopyAttributeValue(el.0, n.0, &mut out)
    });
    if err == kAXErrorSuccess {
        Cf::own(out).ok_or(err)
    } else {
        Err(err)
    }
}

pub fn attr(el: &Cf, name: &str) -> Option<Cf> {
    attr_result(el, name).ok()
}

pub fn attr_string(el: &Cf, name: &str) -> Option<String> {
    attr(el, name).and_then(|v| cf::to_string(v.0))
}

/// Fetch several string attributes in a single AX IPC round-trip (falls back to
/// individual queries if the app rejects the bulk call).
pub fn attrs_strings<const N: usize>(el: &Cf, names: &[&str; N]) -> [String; N] {
    let cf_names: Vec<Cf> = names.iter().map(|n| cf::string(n)).collect();
    let arr = cf::array(&cf_names);
    let mut out: CFArrayRef = ptr::null();
    let err = check(el, unsafe {
        AXUIElementCopyMultipleAttributeValues(el.0, arr.0, 0, &mut out)
    });
    if err == kAXErrorSuccess {
        if let Some(vals) = Cf::own(out) {
            let items = cf::array_items(vals.0);
            if items.len() == N {
                return std::array::from_fn(|i| cf::to_string(items[i]).unwrap_or_default());
            }
        }
    }
    if err == kAXErrorCannotComplete {
        return std::array::from_fn(|_| String::new());
    }
    std::array::from_fn(|i| attr_string(el, names[i]).unwrap_or_default())
}

pub fn attr_bool_result(el: &Cf, name: &str) -> Result<Option<bool>, AXError> {
    attr_result(el, name).map(|v| cf::bool_value(v.0))
}

pub fn settable(el: &Cf, name: &str) -> bool {
    let n = cf::string(name);
    let mut out: u8 = 0;
    let err = check(el, unsafe {
        AXUIElementIsAttributeSettable(el.0, n.0, &mut out)
    });
    err == kAXErrorSuccess && out != 0
}

pub fn set_attr(el: &Cf, name: &str, v: CFTypeRef) -> AXError {
    let n = cf::string(name);
    check(el, unsafe { AXUIElementSetAttributeValue(el.0, n.0, v) })
}

pub fn set_bool(el: &Cf, name: &str, v: bool) -> AXError {
    set_attr(el, name, unsafe {
        if v {
            kCFBooleanTrue
        } else {
            kCFBooleanFalse
        }
    })
}

pub fn perform(el: &Cf, action: &str) -> AXError {
    let a = cf::string(action);
    check(el, unsafe { AXUIElementPerformAction(el.0, a.0) })
}

pub fn window_id(el: &Cf) -> Option<CGWindowID> {
    let mut wid: CGWindowID = 0;
    let err = unsafe { _AXUIElementGetWindow(el.0, &mut wid) };
    (err == kAXErrorSuccess && wid != 0).then_some(wid)
}

pub fn windows(app: &Cf) -> Result<Vec<Cf>, AXError> {
    let arr = attr_result(app, "AXWindows")?;
    Ok(cf::array_items(arr.0)
        .into_iter()
        .filter_map(Cf::retain)
        .collect())
}

pub fn set_position(el: &Cf, p: CGPoint) -> AXError {
    let Some(v) = Cf::own(unsafe { AXValueCreate(kAXValueCGPointType, &p as *const _ as *const c_void) }) else {
        return kAXErrorCannotComplete;
    };
    set_attr(el, "AXPosition", v.0)
}

pub fn set_size(el: &Cf, s: CGSize) -> AXError {
    let Some(v) = Cf::own(unsafe { AXValueCreate(kAXValueCGSizeType, &s as *const _ as *const c_void) }) else {
        return kAXErrorCannotComplete;
    };
    set_attr(el, "AXSize", v.0)
}

pub fn position(el: &Cf) -> Option<CGPoint> {
    let v = attr(el, "AXPosition")?;
    if unsafe { CFGetTypeID(v.0) != AXValueGetTypeID() } {
        return None;
    }
    let mut p = CGPoint::default();
    (unsafe { AXValueGetValue(v.0, kAXValueCGPointType, &mut p as *mut _ as *mut c_void) } != 0)
        .then_some(p)
}

pub fn size(el: &Cf) -> Option<CGSize> {
    let v = attr(el, "AXSize")?;
    if unsafe { CFGetTypeID(v.0) != AXValueGetTypeID() } {
        return None;
    }
    let mut s = CGSize::default();
    (unsafe { AXValueGetValue(v.0, kAXValueCGSizeType, &mut s as *mut _ as *mut c_void) } != 0)
        .then_some(s)
}

/// Close a window the way its close button does.
pub fn close(el: &Cf) -> AXError {
    match attr(el, "AXCloseButton") {
        Some(b) => perform(&b, "AXPress"),
        None => kAXErrorCannotComplete,
    }
}

pub const APP_NOTIFICATIONS: &[&str] = &[
    "AXWindowCreated",
    "AXFocusedWindowChanged",
    "AXApplicationActivated",
    "AXApplicationHidden",
    "AXApplicationShown",
    "AXMainWindowChanged",
];

pub const WINDOW_NOTIFICATIONS: &[&str] = &[
    "AXUIElementDestroyed",
    "AXWindowMiniaturized",
    "AXWindowDeminiaturized",
    "AXMoved",
    "AXResized",
    "AXTitleChanged",
];

/// Create an observer for an app with the app-level notifications, its run loop source
/// on the main run loop (callbacks arrive on the main thread).
pub fn observe_app(pid: i32, cb: AXObserverCallback) -> Option<Cf> {
    unsafe {
        let mut o: AXObserverRef = ptr::null();
        if AXObserverCreate(pid, cb, &mut o) != kAXErrorSuccess {
            return None;
        }
        let obs = Cf::own(o)?;
        let app = app(pid);
        let mut any_ok = false;
        for n in APP_NOTIFICATIONS {
            let s = cf::string(n);
            let e = AXObserverAddNotification(obs.0, app.0, s.0, ptr::null_mut());
            if e == kAXErrorCannotComplete {
                mark_slow(pid);
                return None;
            }
            any_ok |= e == kAXErrorSuccess || e == kAXErrorNotificationAlreadyRegistered;
        }
        if !any_ok {
            return None;
        }
        CFRunLoopAddSource(
            CFRunLoopGetMain(),
            AXObserverGetRunLoopSource(obs.0),
            kCFRunLoopDefaultMode,
        );
        Some(obs)
    }
}

pub fn watch_window(obs: &Cf, win: &Cf) {
    for n in WINDOW_NOTIFICATIONS {
        let s = cf::string(n);
        unsafe { AXObserverAddNotification(obs.0, win.0, s.0, ptr::null_mut()) };
    }
}

pub fn unobserve(obs: &Cf) {
    unsafe {
        CFRunLoopRemoveSource(
            CFRunLoopGetMain(),
            AXObserverGetRunLoopSource(obs.0),
            kCFRunLoopDefaultMode,
        )
    };
}

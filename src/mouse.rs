//! Mouse: focus follows mouse, modifier+drag to move, modifier+right-drag to resize.
//!
//! The event tap callback sits in the system's input path, so it never makes AX calls
//! itself: window frames during a drag go to a worker thread (latest value wins), and
//! focus-follows-mouse is deferred to the main loop. Dropping a dragged tiled window
//! is handled by the reconcile pass (swap with the tile under the cursor, or a resize
//! of the split), exactly like a title-bar drag.
#![allow(non_upper_case_globals)] // CoreGraphics constant names in match patterns
use crate::ax;
use crate::cf::Cf;
use crate::ffi::*;
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex};

fn cgrect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect {
        origin: CGPoint { x, y },
        size: CGSize {
            width: w,
            height: h,
        },
    }
}

/// A modifier drag is in progress (its swallowed mouse-down never reaches the system's
/// button state, so snapshots ask us).
pub fn dragging() -> bool {
    DRAGGING.load(Ordering::SeqCst)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Move,
    Resize { left: bool, top: bool },
}

impl Kind {
    /// Move drags use the left button, resize drags the right one.
    fn is_move(&self) -> bool {
        matches!(self, Kind::Move)
    }
}

struct Drag {
    el: Cf,
    kind: Kind,
    start_mouse: CGPoint,
    start: CGRect,
}

#[derive(Default)]
pub struct Settings {
    pub modifier: u64, // 0 = off
    pub focus_follows_mouse: bool,
}

thread_local! {
    static DRAG: RefCell<Option<Drag>> = const { RefCell::new(None) };
    static TAP: RefCell<Option<Cf>> = const { RefCell::new(None) };
}
pub static SETTINGS: Mutex<Settings> = Mutex::new(Settings {
    modifier: 0,
    focus_follows_mouse: false,
});

/// Hooks into the window manager, supplied by main (keeps this module free of WM state).
pub struct Hooks {
    /// Mouse went down somewhere (any button, any modifiers): drop detection.
    pub on_down: fn(),
    /// Window under the point, if it is a normal window we can move: (AX element, frame).
    pub grab: fn(CGPoint) -> Option<(Cf, CGRect)>,
    /// Mouse moved (focus follows mouse; handled later on the main loop).
    pub on_move: fn(CGPoint),
    /// Drag finished.
    pub on_up: fn(),
}
static HOOKS: Mutex<Option<Hooks>> = Mutex::new(None);

pub static EVENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub static GRABS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A modifier drag is in progress. The swallowed mouse-down never reaches the system's
/// button state, so the reconcile loop must ask us instead.
pub static DRAGGING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WORKER_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static PENDING: Mutex<Option<(Cf, CGRect)>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();

fn worker() {
    loop {
        let job = {
            let mut g = PENDING.lock().unwrap();
            while g.is_none() {
                g = WAKE.wait(g).unwrap();
            }
            WORKER_BUSY.store(true, Ordering::SeqCst);
            g.take().unwrap()
        };
        let (el, r) = job;
        ax::set_position(&el, r.origin);
        if r.size.width > 0.0 {
            ax::set_size(&el, r.size);
        }
        WORKER_BUSY.store(false, Ordering::SeqCst);
    }
}

fn push(el: &Cf, r: CGRect) {
    *PENDING.lock().unwrap() = Some((el.clone(), r));
    WAKE.notify_one();
}

extern "C" fn callback(
    _proxy: *const c_void,
    ty: u32,
    event: CFTypeRef,
    _refcon: *mut c_void,
) -> CFTypeRef {
    if ty == kCGEventTapDisabledByTimeout || ty == kCGEventTapDisabledByUserInput {
        TAP.with(|t| {
            if let Some(t) = t.borrow().as_ref() {
                unsafe { CGEventTapEnable(t.0, true) };
            }
        });
        return event;
    }
    EVENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (modifier, ffm) = {
        let s = SETTINGS.lock().unwrap();
        (s.modifier, s.focus_follows_mouse)
    };
    let hooks = HOOKS.lock().unwrap();
    let Some(h) = hooks.as_ref() else {
        return event;
    };
    let loc = unsafe { CGEventGetLocation(event) };
    let flags = unsafe { CGEventGetFlags(event) };
    let mods = flags
        & (kCGEventFlagMaskShift
            | kCGEventFlagMaskControl
            | kCGEventFlagMaskAlternate
            | kCGEventFlagMaskCommand);
    match ty {
        kCGEventLeftMouseDown | kCGEventRightMouseDown => {
            if DRAG.with(|d| d.borrow().is_some()) {
                return event; // other button during a drag: leave the drag alone
            }
            let grabbing = modifier != 0 && mods == modifier;
            // only presses tessel tracks (left button, or a modifier grab) start a drop check
            if ty == kCGEventLeftMouseDown || grabbing {
                (h.on_down)();
            }
            if grabbing {
                if let Some((el, start)) = (h.grab)(loc) {
                    GRABS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let kind = if ty == kCGEventLeftMouseDown {
                        Kind::Move
                    } else {
                        let cx = start.origin.x + start.size.width / 2.0;
                        let cy = start.origin.y + start.size.height / 2.0;
                        Kind::Resize {
                            left: loc.x < cx,
                            top: loc.y < cy,
                        }
                    };
                    DRAG.with(|d| {
                        *d.borrow_mut() = Some(Drag {
                            el,
                            kind,
                            start_mouse: loc,
                            start,
                        })
                    });
                    DRAGGING.store(true, Ordering::SeqCst);
                    return std::ptr::null(); // swallow: the app must not see this click
                }
            }
            event
        }
        kCGEventLeftMouseDragged | kCGEventRightMouseDragged => DRAG.with(|d| {
            let d = d.borrow();
            let Some(d) = d.as_ref() else { return event };
            if d.kind.is_move() != (ty == kCGEventLeftMouseDragged) {
                return event; // the other button
            }
            let (dx, dy) = (loc.x - d.start_mouse.x, loc.y - d.start_mouse.y);
            let s = d.start;
            let r = match d.kind {
                Kind::Move => cgrect(s.origin.x + dx, s.origin.y + dy, 0.0, 0.0),
                Kind::Resize { left, top } => {
                    // clamp to a minimum size; a clamped left/top edge stays put
                    let w = (if left {
                        s.size.width - dx
                    } else {
                        s.size.width + dx
                    })
                    .max(100.0);
                    let hh = (if top {
                        s.size.height - dy
                    } else {
                        s.size.height + dy
                    })
                    .max(60.0);
                    let x = if left {
                        s.origin.x + s.size.width - w
                    } else {
                        s.origin.x
                    };
                    let y = if top {
                        s.origin.y + s.size.height - hh
                    } else {
                        s.origin.y
                    };
                    cgrect(x, y, w, hh)
                }
            };
            push(&d.el, r);
            std::ptr::null()
        }),
        kCGEventLeftMouseUp | kCGEventRightMouseUp => {
            // only the button that started the drag ends it
            let was = DRAG.with(|d| {
                let mut d = d.borrow_mut();
                let ours = d
                    .as_ref()
                    .is_some_and(|d| d.kind.is_move() == (ty == kCGEventLeftMouseUp));
                if ours {
                    d.take();
                }
                ours
            });
            if was {
                // let the last frame land before the drop is evaluated (bounded wait)
                let t0 = std::time::Instant::now();
                while (PENDING.lock().unwrap().is_some() || WORKER_BUSY.load(Ordering::SeqCst))
                    && t0.elapsed() < std::time::Duration::from_millis(60)
                {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                // a frame still queued (slow app) must not land after the drop is tiled
                PENDING.lock().unwrap().take();
                DRAGGING.store(false, Ordering::SeqCst);
                (h.on_up)();
                return std::ptr::null();
            }
            event
        }
        kCGEventMouseMoved => {
            // a button-less move means any drag is over, even if we missed its mouse-up
            // (e.g. while the tap was briefly disabled); never leave tiling frozen
            if DRAGGING.load(Ordering::SeqCst) {
                DRAG.with(|d| d.borrow_mut().take());
                DRAGGING.store(false, Ordering::SeqCst);
                (h.on_up)();
            }
            if ffm {
                (h.on_move)(loc);
            }
            event
        }
        _ => event,
    }
}

/// Install the event tap on the main run loop. Returns false without Accessibility.
pub fn install(hooks: Hooks) -> bool {
    *HOOKS.lock().unwrap() = Some(hooks);
    let mask: u64 = [
        kCGEventLeftMouseDown,
        kCGEventLeftMouseUp,
        kCGEventRightMouseDown,
        kCGEventRightMouseUp,
        kCGEventMouseMoved,
        kCGEventLeftMouseDragged,
        kCGEventRightMouseDragged,
    ]
    .iter()
    .fold(0, |m, t| m | (1u64 << t));
    unsafe {
        // kCGSessionEventTap = 1, kCGHeadInsertEventTap = 0, kCGEventTapOptionDefault = 0
        let Some(tap) = Cf::own(CGEventTapCreate(
            1,
            0,
            0,
            mask,
            callback,
            std::ptr::null_mut(),
        )) else {
            return false;
        };
        let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap.0, 0);
        CFRunLoopAddSource(CFRunLoopGetMain(), src, kCFRunLoopCommonModes);
        CGEventTapEnable(tap.0, true);
        TAP.with(|t| *t.borrow_mut() = Some(tap));
    }
    std::thread::spawn(worker);
    true
}

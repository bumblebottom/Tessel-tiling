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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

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

thread_local! {
    static DRAG: RefCell<Option<Drag>> = const { RefCell::new(None) };
    static TAP: RefCell<Option<Cf>> = const { RefCell::new(None) };
}
static MODIFIER: AtomicU64 = AtomicU64::new(0);
static FOCUS_FOLLOWS_MOUSE: AtomicBool = AtomicBool::new(false);

pub fn set_settings(modifier: u64, focus_follows_mouse: bool) {
    MODIFIER.store(modifier, Ordering::Relaxed);
    FOCUS_FOLLOWS_MOUSE.store(focus_follows_mouse, Ordering::Relaxed);
}

/// Hooks into the window manager, supplied by main (keeps this module free of WM state).
pub struct Hooks {
    /// Window under the point, if it is a normal window we can move: (AX element, frame).
    pub grab: fn(CGPoint) -> Option<(Cf, CGRect)>,
    /// Mouse moved (focus follows mouse; handled later on the main loop).
    pub on_move: fn(CGPoint),
    /// Drag finished.
    pub on_up: fn(),
}
static HOOKS: OnceLock<Hooks> = OnceLock::new();

pub static GRABS: AtomicUsize = AtomicUsize::new(0);

/// A modifier drag is in progress. The swallowed mouse-down never reaches the system's
/// button state, so the reconcile loop must ask us instead.
pub static DRAGGING: AtomicBool = AtomicBool::new(false);
static WORKER_BUSY: AtomicBool = AtomicBool::new(false);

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
    let modifier = MODIFIER.load(Ordering::Relaxed);
    let ffm = FOCUS_FOLLOWS_MOUSE.load(Ordering::Relaxed);
    let Some(h) = HOOKS.get() else {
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
            if modifier != 0 && mods == modifier {
                if let Some((el, start)) = (h.grab)(loc) {
                    GRABS.fetch_add(1, Ordering::Relaxed);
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
                PENDING.lock().unwrap().take();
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
    let _ = HOOKS.set(hooks);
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
        let Some(src) = Cf::own(CFMachPortCreateRunLoopSource(std::ptr::null(), tap.0, 0)) else {
            return false;
        };
        CFRunLoopAddSource(CFRunLoopGetMain(), src.0, kCFRunLoopCommonModes);
        drop(src);
        CGEventTapEnable(tap.0, true);
        TAP.with(|t| *t.borrow_mut() = Some(tap));
    }
    std::thread::spawn(worker);
    true
}

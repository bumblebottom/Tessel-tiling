//! The macOS side: builds snapshots of the world for the model and carries out its
//! effects.
//!
//! Every Accessibility call is IPC into an app and blocks while that app is busy, so
//! each app gets its own worker thread: looking up its windows, moving them, raising,
//! closing. A hung app delays only itself. The main thread only talks to the window
//! server (fast, never blocks on apps), except for reading the focused window.
use crate::ax;
use crate::cf::Cf;
use crate::ffi::*;
use crate::geom::{rect, Point, Rect};
use crate::layout::Wid;
use crate::model::{Effect, Kind, Monitor, Snapshot, WinInfo};
use crate::sky;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

extern "C" {
    fn tessel_screens(ids: *mut u32, frames: *mut f64, visible: *mut f64, max: i32) -> i32;
    fn tessel_app_name(pid: i32, buf: *mut u8, len: i32) -> i32;
    fn tessel_pid_for_bundle(bundle: *const u8) -> i32;
    fn tessel_notify_changed();
    fn tessel_login_session(buf: *mut u8, len: i32) -> i32;
}

/// Post the "workspaces changed" distributed notification for menu bar indicators.
pub fn notify_changed() {
    unsafe { tessel_notify_changed() }
}

pub fn to_rect(r: CGRect) -> Rect {
    rect(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

pub fn monitors() -> Vec<Monitor> {
    let mut ids = [0u32; 16];
    let mut fr = [0f64; 64];
    let mut vis = [0f64; 64];
    let n = (unsafe { tessel_screens(ids.as_mut_ptr(), fr.as_mut_ptr(), vis.as_mut_ptr(), 16) }
        .max(0) as usize)
        .min(16);
    (0..n)
        .map(|i| Monitor {
            id: ids[i],
            frame: rect(fr[4 * i], fr[4 * i + 1], fr[4 * i + 2], fr[4 * i + 3]),
            visible: rect(vis[4 * i], vis[4 * i + 1], vis[4 * i + 2], vis[4 * i + 3]),
        })
        .filter(|m| m.frame.w > 0.0 && m.frame.h > 0.0)
        .collect()
}

/// A string the shim writes into a buffer (it returns 0 if it has none).
fn shim_string(f: impl FnOnce(*mut u8, i32) -> i32) -> String {
    let mut buf = [0u8; 256];
    if f(buf.as_mut_ptr(), buf.len() as i32) == 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(0);
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

pub fn app_name(pid: i32) -> String {
    shim_string(|buf, len| unsafe { tessel_app_name(pid, buf, len) })
}

/// Names this login ("" if unknown). Window ids mean nothing in another one.
pub fn login_session() -> String {
    shim_string(|buf, len| unsafe { tessel_login_session(buf, len) })
}

// ---------------------------------------------------------------------- workers

/// Bumped whenever tessel intentionally moves focus (a stale `Lift` must not restore
/// focus to an older window afterwards).
static FOCUS_GEN: AtomicU64 = AtomicU64::new(0);
/// At most one `Job::Lift` runs at a time across all per-app workers.
static LIFTING: AtomicBool = AtomicBool::new(false);

struct LiftGuard;
impl Drop for LiftGuard {
    fn drop(&mut self) {
        LIFTING.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FramePlan {
    Pos,
    Size,
    PosThenSize,
    SizeThenPos,
    SizePosSize,
}

impl FramePlan {
    /// Make the AX calls, stopping when the app is gone or doesn't answer.
    fn run(self, el: &Cf, rect: CGRect) -> AXError {
        let pos = || ax::set_position(el, rect.origin);
        let size = || ax::set_size(el, rect.size);
        let steps: &[&dyn Fn() -> AXError] = match self {
            FramePlan::Pos => &[&pos],
            FramePlan::Size => &[&size],
            FramePlan::PosThenSize => &[&pos, &size],
            FramePlan::SizeThenPos => &[&size, &pos],
            FramePlan::SizePosSize => &[&size, &pos, &size],
        };
        let mut err = kAXErrorSuccess;
        for step in steps {
            err = step();
            if err == kAXErrorInvalidUIElement || err == kAXErrorCannotComplete {
                break;
            }
        }
        err
    }
}

/// Choose the minimal safe sequence of AXPosition / AXSize calls to move a window from
/// `cur` to `target`. Avoids redundant AXSize calls (which trigger full app relayouts)
/// when size or origin is unchanged, or when a 2-step order cannot clamp against a screen edge.
fn frame_plan(cur: Option<Rect>, target: Rect, resize: bool, cur_on_screen: bool) -> FramePlan {
    if !resize {
        return FramePlan::Pos;
    }
    let Some(cur) = cur else {
        return FramePlan::SizePosSize;
    };
    let need_pos = !cur.same_origin(&target, 0.25);
    let need_size = !cur.same_size(&target, 0.25);
    match (need_pos, need_size) {
        (true, false) => FramePlan::Pos,
        (false, true) => FramePlan::Size,
        (false, false) => FramePlan::PosThenSize,
        (true, true) => {
            // Growing/same on both axes: moving first places (target.origin, cur.size)
            // completely inside target (on screen), so neither call clamps.
            if target.w >= cur.w - 0.25 && target.h >= cur.h - 0.25 {
                FramePlan::PosThenSize
            // Shrinking/same on both axes while on screen: shrinking first stays inside
            // cur (on screen), then moving puts it at target without clamping.
            } else if cur_on_screen && target.w <= cur.w + 0.25 && target.h <= cur.h + 0.25 {
                FramePlan::SizeThenPos
            } else {
                // Mixed grow+shrink across axes, or shrinking from a hidden corner:
                // keep the conservative 3-step sequence.
                FramePlan::SizePosSize
            }
        }
    }
}

enum Job {
    /// Create the app's observer (app-level notifications) and watch already-resolved windows.
    Observe(AXObserverCallback, Vec<Cf>),
    /// Find these windows' AX elements and details (window server frames, for apps
    /// whose elements don't tell their window id).
    Resolve(Vec<(Wid, CGRect)>),
    /// Inspect an AX element handed to us directly by AXWindowCreated (skips AXWindows).
    Inspect(Cf),
    Frame {
        wid: Wid,
        el: Cf,
        rect: CGRect,
        plan: FramePlan,
        seq: u64,
    },
    Raise(Cf),
    /// Activate the app and raise the window in front of `over`, then give focus back to
    /// `back` (pid, window) unraised if `focus_gen` is still current.
    Lift {
        wid: Wid,
        el: Cf,
        over: Wid,
        back: Option<(i32, Wid)>,
        focus_gen: u64,
        _guard: LiftGuard,
    },
    Close(Cf),
    Title(Wid, Cf),
}

pub enum Msg {
    Observer(i32, bool),
    Resolved {
        pid: i32,
        wid: Wid,
        el: Cf,
        role: String,
        subrole: String,
        title: String,
        resizable: bool,
    },
    NotFound(Vec<Wid>),
    Stale(Wid),
    Title(Wid, String),
    /// A frame job finished: window, sequence number, seconds spent in AX calls.
    Applied(Wid, u64, f64),
}

static OUTBOX: Mutex<Vec<Msg>> = Mutex::new(Vec::new());

fn post(m: Msg) {
    OUTBOX.lock().unwrap().push(m);
    crate::wake_main();
}

pub fn take_messages() -> Vec<Msg> {
    std::mem::take(&mut *OUTBOX.lock().unwrap())
}

pub fn has_messages() -> bool {
    !OUTBOX.lock().unwrap().is_empty()
}

const EUI_RESTORE_DELAY: Duration = Duration::from_millis(200);
const EUI_RECHECK_SECS: f64 = 30.0;

fn probe_eui(app: &Cf, eui: &mut Option<bool>, eui_checked: &mut f64) {
    match ax::attr_bool_result(app, "AXEnhancedUserInterface") {
        Ok(v) => {
            *eui = Some(v == Some(true));
            *eui_checked = ax::now();
        }
        Err(e) if e == kAXErrorCannotComplete => {} // timed out; retry later
        Err(_) => {
            // attribute unsupported or unset: off
            *eui = Some(false);
            *eui_checked = ax::now();
        }
    }
}

fn worker(pid: i32, rx: Receiver<Job>) {
    let app = ax::app(pid);
    let mut obs: Option<Cf> = None;
    let mut eui: Option<bool> = None;
    let mut eui_checked: f64 = 0.0;
    let mut eui_restore_at: Option<Instant> = None;
    loop {
        let first = match eui_restore_at {
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(j) => j,
                    Err(RecvTimeoutError::Timeout) => {
                        if !ax::is_slow(pid) {
                            ax::set_bool(&app, "AXEnhancedUserInterface", true);
                        }
                        eui_restore_at = None;
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(j) => j,
                Err(_) => break,
            },
        };
        // drain what is queued; newest frame/title per window wins, and background title
        // refreshes run after latency-critical jobs
        let mut batch = vec![first];
        while let Ok(j) = rx.try_recv() {
            match &j {
                Job::Frame { wid, .. } => {
                    let w = *wid;
                    // superseded by a newer frame (main thread already overwrote inflight seq)
                    batch.retain(|b| !matches!(b, Job::Frame { wid, .. } if *wid == w));
                }
                Job::Title(wid, _) => {
                    let w = *wid;
                    batch.retain(|b| !matches!(b, Job::Title(tw, _) if *tw == w));
                }
                _ => {}
            }
            batch.push(j);
        }
        if batch.len() > 1 {
            let mut titles = vec![];
            let mut urgent = Vec::with_capacity(batch.len());
            for j in batch {
                if matches!(j, Job::Title(..)) {
                    titles.push(j);
                } else {
                    urgent.push(j);
                }
            }
            urgent.extend(titles);
            batch = urgent;
        }
        let has_frames = batch.iter().any(|j| matches!(j, Job::Frame { .. }));
        // Chromium/Electron apps (and any app while an assistive tool is running) animate
        // or delay frame changes while "enhanced user interface" is on: switch it off
        // around our changes, as every macOS tiler does. Cache the off state so normal
        // apps pay 0 AX calls per batch, and debounce restoring it across rapid bursts.
        if has_frames && !ax::is_slow(pid) && eui_restore_at.is_none() {
            if eui.is_none() || eui == Some(true) {
                probe_eui(&app, &mut eui, &mut eui_checked);
            }
            if eui == Some(true) {
                ax::set_bool(&app, "AXEnhancedUserInterface", false);
                eui_restore_at = Some(Instant::now() + EUI_RESTORE_DELAY);
            }
        }
        for job in batch {
            match job {
                Job::Observe(cb, existing) => {
                    if obs.is_none() && !ax::is_slow(pid) {
                        obs = ax::observe_app(pid, cb);
                        if let Some(o) = obs.as_ref() {
                            for el in existing {
                                ax::watch_window(o, &el);
                            }
                        }
                    }
                    post(Msg::Observer(pid, obs.is_some()));
                    if eui.is_none() && !ax::is_slow(pid) {
                        probe_eui(&app, &mut eui, &mut eui_checked);
                    }
                }
                Job::Resolve(wanted) => resolve(pid, &app, obs.as_ref(), wanted),
                Job::Inspect(el) => {
                    if !ax::is_slow(pid) {
                        if let Some(wid) = ax::window_id(&el) {
                            resolve_one(pid, obs.as_ref(), wid, el);
                        }
                    }
                }
                Job::Frame {
                    wid,
                    el,
                    rect,
                    plan,
                    seq,
                } => {
                    if ax::is_slow(pid) {
                        post(Msg::Applied(wid, seq, 0.0));
                        continue; // the main loop notices the frame didn't land and retries
                    }
                    let t_ax = ax::now();
                    let err = plan.run(&el, rect);
                    if err == kAXErrorInvalidUIElement {
                        post(Msg::Stale(wid));
                    }
                    post(Msg::Applied(wid, seq, ax::now() - t_ax));
                }
                Job::Raise(el) => {
                    if !ax::is_slow(pid) {
                        ax::perform(&el, "AXRaise");
                    }
                }
                Job::Lift {
                    wid,
                    el,
                    over,
                    back,
                    focus_gen,
                    _guard,
                } => {
                    if !ax::is_slow(pid) && FOCUS_GEN.load(Ordering::Acquire) == focus_gen {
                        sky::lift(pid, wid, &el, over, back, || {
                            FOCUS_GEN.load(Ordering::Acquire) == focus_gen
                        });
                    }
                }
                Job::Close(el) => {
                    ax::close(&el);
                }
                Job::Title(wid, el) => {
                    if !ax::is_slow(pid) {
                        if let Some(t) = ax::attr_string(&el, "AXTitle") {
                            post(Msg::Title(wid, t));
                        }
                    }
                }
            }
        }
        if has_frames {
            if eui_restore_at.is_some() {
                eui_restore_at = Some(Instant::now() + EUI_RESTORE_DELAY);
            } else if eui == Some(false)
                && !ax::is_slow(pid)
                && ax::now() - eui_checked > EUI_RECHECK_SECS
            {
                // Periodic lazy re-check off the critical path (after Msg::Applied).
                probe_eui(&app, &mut eui, &mut eui_checked);
            }
        }
    }
    if eui_restore_at.is_some() && !ax::is_slow(pid) {
        ax::set_bool(&app, "AXEnhancedUserInterface", true);
    }
    if let Some(o) = obs {
        ax::unobserve(&o);
    }
}

fn resolve_one(pid: i32, obs: Option<&Cf>, wid: Wid, el: Cf) {
    let [role, subrole, title] = ax::attrs_strings(&el, &["AXRole", "AXSubrole", "AXTitle"]);
    let managed_role = role == "AXWindow"
        && matches!(
            subrole.as_str(),
            "AXStandardWindow" | "AXDialog" | "AXSystemDialog" | "AXFloatingWindow"
        );
    let resizable = if managed_role {
        ax::settable(&el, "AXSize")
    } else {
        false
    };
    let watch_el = managed_role.then(|| el.clone());
    post(Msg::Resolved {
        pid,
        wid,
        el,
        role,
        subrole,
        title,
        resizable,
    });
    if let (Some(o), Some(wel)) = (obs, watch_el) {
        ax::watch_window(o, &wel);
    }
}

fn resolve(pid: i32, app: &Cf, obs: Option<&Cf>, wanted_frames: Vec<(Wid, CGRect)>) {
    let wanted: Vec<Wid> = wanted_frames.iter().map(|w| w.0).collect();
    let dbg = std::env::var_os("TESSEL_DEBUG").is_some();
    if ax::is_slow(pid) {
        if dbg {
            crate::log(format!("resolve {pid}: app marked slow"));
        }
        post(Msg::NotFound(wanted));
        return;
    }
    let list = match ax::windows(app) {
        Ok(l) => l,
        Err(e) => {
            if dbg {
                crate::log(format!("resolve {pid}: AXWindows error {e}"));
            }
            post(Msg::NotFound(wanted));
            return;
        }
    };
    if dbg {
        let ids: Vec<_> = list.iter().map(ax::window_id).collect();
        crate::log(format!("resolve {pid}: want {wanted:?}, AXWindows {ids:?}"));
    }
    let mut missing: HashSet<Wid> = wanted.iter().copied().collect();
    let mut found: Vec<(Wid, Cf)> = vec![];
    let mut anonymous: Vec<Cf> = vec![];
    for el in list {
        match ax::window_id(&el) {
            Some(wid) => {
                if missing.remove(&wid) {
                    found.push((wid, el));
                }
            }
            None => anonymous.push(el),
        }
    }
    // elements whose window id can't be read: match them by their exact frame
    for el in anonymous {
        if missing.is_empty() {
            break;
        }
        let (Some(p), Some(sz)) = (ax::position(&el), ax::size(&el)) else {
            continue;
        };
        let same = |r: &CGRect| {
            (r.origin.x - p.x).abs() < 1.0
                && (r.origin.y - p.y).abs() < 1.0
                && (r.size.width - sz.width).abs() < 1.0
                && (r.size.height - sz.height).abs() < 1.0
        };
        let cands: Vec<Wid> = wanted_frames
            .iter()
            .filter(|(w, r)| missing.contains(w) && same(r))
            .map(|x| x.0)
            .collect();
        if let [wid] = cands[..] {
            missing.remove(&wid);
            found.push((wid, el));
        }
    }
    for (wid, el) in found {
        resolve_one(pid, obs, wid, el);
    }
    if !missing.is_empty() {
        if dbg {
            crate::log(format!(
                "resolve {pid}: {missing:?} not among {} listed",
                wanted.len()
            ));
        }
        post(Msg::NotFound(missing.into_iter().collect()));
    }
}

// ---------------------------------------------------------------------- platform

struct App {
    tx: Sender<Job>,
    name: String,
    observed: bool,
    observing: bool,
    next_observe: f64,
}

pub struct PWin {
    pub pid: i32,
    pub el: Cf,
    pub title: String,
    pub kind: Kind,
    /// Its frame as the window server reported it in the last snapshot (picks the
    /// fewest AX calls for the next move).
    pub bounds: Option<CGRect>,
}

pub struct Platform {
    apps: HashMap<i32, App>,
    pub wins: HashMap<Wid, PWin>,
    /// Lookups in progress: when requested.
    resolving: HashMap<Wid, f64>,
    /// Lookups that failed: (retry after, tries).
    not_found: HashMap<Wid, (f64, u32)>,
    /// Windows that aren't real windows (menus, popovers, unknown subroles).
    ignored: HashSet<Wid>,
    pid_of: HashMap<Wid, i32>,
    last_spaces: Vec<u64>,
    /// The displays as of the last snapshot.
    monitors_cache: Vec<Monitor>,
    pub focused: Option<Wid>,
    pub focus_dirty: bool,
    last_focus_read: f64,
    self_pid: i32,
    last_prune: f64,
    callback: AXObserverCallback,
    /// Windows their app said were destroyed or minimized: out of the layout at once,
    /// though the window server still shows them during the close / genie animation.
    gone: HashMap<Wid, f64>,
    /// Frames handed to a worker and not applied yet: window -> latest sequence number.
    inflight: HashMap<Wid, u64>,
    /// When each in-flight frame was sent, and how long landed ones took (timing log).
    sent_at: HashMap<Wid, f64>,
    /// (window, seconds from sent to applied, seconds of that in AX calls)
    pub landed: Vec<(Wid, f64, f64)>,
    seq: u64,
    /// Testing: manage only this app's windows and never touch focus elsewhere
    /// (TESSEL_SANDBOX_PID), so a dev daemon can run next to the real setup.
    pub sandbox: Option<i32>,
}

impl Platform {
    pub fn new(callback: AXObserverCallback) -> Platform {
        Platform {
            apps: HashMap::new(),
            wins: HashMap::new(),
            resolving: HashMap::new(),
            not_found: HashMap::new(),
            ignored: HashSet::new(),
            pid_of: HashMap::new(),
            last_spaces: vec![],
            monitors_cache: vec![],
            focused: None,
            focus_dirty: true,
            last_focus_read: 0.0,
            self_pid: std::process::id() as i32,
            last_prune: 0.0,
            callback,
            inflight: HashMap::new(),
            sent_at: HashMap::new(),
            landed: vec![],
            seq: 0,
            gone: HashMap::new(),
            sandbox: std::env::var("TESSEL_SANDBOX_PID")
                .ok()
                .and_then(|v| v.parse().ok()),
        }
    }

    /// Start tracking an app (worker thread, observer).
    pub fn ensure_app(&mut self, pid: i32) {
        if pid <= 0 || pid == self.self_pid {
            return;
        }
        let t = ax::now();
        let existing: Vec<Cf> = self
            .wins
            .values()
            .filter(|w| w.pid == pid)
            .map(|w| w.el.clone())
            .collect();
        if let Some(a) = self.apps.get_mut(&pid) {
            if !a.observed && !a.observing && t >= a.next_observe {
                a.observing = true;
                let _ = a.tx.send(Job::Observe(self.callback, existing));
            }
            if a.name.is_empty() {
                a.name = app_name(pid);
            }
            return;
        }
        let (tx, rx) = channel();
        if std::thread::Builder::new()
            .name(format!("app-{pid}"))
            .spawn(move || worker(pid, rx))
            .is_err()
        {
            return;
        }
        let _ = tx.send(Job::Observe(self.callback, existing));
        self.apps.insert(
            pid,
            App {
                tx,
                name: app_name(pid),
                observed: false,
                observing: true,
                next_observe: t + 2.0,
            },
        );
    }

    /// The app quit.
    pub fn forget_app(&mut self, pid: i32) {
        self.apps.remove(&pid); // dropping the sender ends its worker
        let gone: Vec<Wid> = self
            .pid_of
            .iter()
            .filter(|(_, &p)| p == pid)
            .map(|(&w, _)| w)
            .collect();
        for w in gone {
            self.inflight.remove(&w);
            self.sent_at.remove(&w);
            self.resolving.remove(&w);
            self.not_found.remove(&w);
            self.ignored.remove(&w);
            self.gone.remove(&w);
        }
        self.wins.retain(|_, w| w.pid != pid);
        self.pid_of.retain(|_, p| *p != pid);
        ax::forget_slow(pid);
    }

    fn send(&mut self, pid: i32, job: Job) -> bool {
        self.ensure_app(pid);
        if let Some(a) = self.apps.get(&pid) {
            if a.tx.send(job).is_ok() {
                return true;
            }
            self.apps.remove(&pid);
        }
        false
    }

    pub fn handle_messages(&mut self) {
        let t = ax::now();
        for m in take_messages() {
            match m {
                Msg::Observer(pid, ok) => {
                    if let Some(a) = self.apps.get_mut(&pid) {
                        a.observing = false;
                        a.observed = ok;
                        a.next_observe = t + 2.0;
                    }
                }
                Msg::Resolved {
                    pid,
                    wid,
                    el,
                    role,
                    subrole,
                    title,
                    resizable,
                } => {
                    self.resolving.remove(&wid);
                    self.not_found.remove(&wid);
                    let kind = match (role.as_str(), subrole.as_str()) {
                        ("AXWindow", "AXStandardWindow") if resizable => Kind::Tile,
                        (
                            "AXWindow",
                            "AXStandardWindow" | "AXDialog" | "AXSystemDialog" | "AXFloatingWindow",
                        ) if !resizable => Kind::Fixed,
                        ("AXWindow", "AXDialog" | "AXSystemDialog" | "AXFloatingWindow") => {
                            Kind::Float
                        }
                        _ => {
                            self.ignored.insert(wid);
                            continue;
                        }
                    };
                    self.wins.insert(
                        wid,
                        PWin {
                            pid,
                            el,
                            title,
                            kind,
                            bounds: None,
                        },
                    );
                }
                Msg::NotFound(wids) => {
                    for w in wids {
                        self.resolving.remove(&w);
                        let tries = self.not_found.get(&w).map(|x| x.1).unwrap_or(0) + 1;
                        // a new window is often listed by the window server a moment before
                        // its app lists it: retry soon, then back off
                        let wait = match tries {
                            1 => 0.015,
                            2 => 0.04,
                            3 => 0.1,
                            4 => 0.3,
                            5 => 1.0,
                            _ => 5.0,
                        };
                        self.not_found.insert(w, (t + wait, tries));
                    }
                }
                Msg::Stale(w) => {
                    crate::log(format!(
                        "window {w}: stale AX reference, looking it up again"
                    ));
                    self.wins.remove(&w);
                }
                Msg::Applied(w, seq, ax_time) => {
                    if self.inflight.get(&w) == Some(&seq) {
                        self.inflight.remove(&w);
                        if let Some(t) = self.sent_at.remove(&w) {
                            if self.landed.len() < 256 {
                                self.landed.push((w, ax::now() - t, ax_time));
                            }
                        }
                    }
                }
                Msg::Title(w, title) => {
                    if let Some(x) = self.wins.get_mut(&w) {
                        x.title = title;
                    }
                }
            }
        }
    }

    /// Earliest pending resolve-retry deadline, so the timer wakes right on time.
    /// Only those after the last snapshot (`after`): one already due then was either looked
    /// up by it, or can't be for now (its app hid the window or isn't responding). That one
    /// waits for the regular pass instead of keeping the main loop spinning.
    pub fn next_retry_at(&self, after: f64) -> Option<f64> {
        self.not_found
            .values()
            .map(|&(at, _)| at)
            .filter(|&at| at > after)
            .min_by(f64::total_cmp)
    }

    /// Which of our windows an AX element is (for notifications about dying windows,
    /// whose window id may no longer be readable).
    pub fn wid_for_element(&self, el: AXUIElementRef) -> Option<Wid> {
        if el.is_null() {
            return None;
        }
        let mut wid = 0u32;
        if unsafe { _AXUIElementGetWindow(el, &mut wid) } == kAXErrorSuccess && wid != 0 {
            return Some(wid);
        }
        let mut pid = 0;
        unsafe { AXUIElementGetPid(el, &mut pid) };
        self.wins
            .iter()
            .find(|(_, x)| x.pid == pid && unsafe { CFEqual(x.el.0, el) } != 0)
            .map(|(&w, _)| w)
    }

    /// AXWindowCreated gave us the new window's AX element directly: inspect it on the
    /// worker thread immediately (skips waiting for snapshot + AXWindows).
    pub fn inspect_element(&mut self, pid: i32, el: AXUIElementRef) {
        if pid <= 0 || pid == self.self_pid || self.sandbox.is_some_and(|s| s != pid) || el.is_null()
        {
            return;
        }
        self.retry_app(pid);
        let mut wid = 0u32;
        if unsafe { _AXUIElementGetWindow(el, &mut wid) } == kAXErrorSuccess && wid != 0 {
            if self.wins.contains_key(&wid) || self.ignored.contains(&wid) {
                return;
            }
            self.pid_of.insert(wid, pid);
            self.resolving.insert(wid, ax::now());
        }
        if let Some(retained) = Cf::retain(el) {
            if !self.send(pid, Job::Inspect(retained)) && wid != 0 {
                self.resolving.remove(&wid);
            }
        }
    }

    /// The app announced a new window: look up its unresolved windows again now.
    pub fn retry_app(&mut self, pid: i32) {
        let ws: Vec<Wid> = self
            .not_found
            .keys()
            .copied()
            .filter(|w| self.pid_of.get(w) == Some(&pid))
            .collect();
        for w in ws {
            self.not_found.remove(&w);
        }
    }

    /// The app destroyed or minimized the window: leave it out from now on.
    pub fn mark_gone(&mut self, wid: Wid) {
        if self.wins.contains_key(&wid) {
            self.gone.insert(wid, ax::now());
        }
    }

    /// Deminiaturized: back in.
    pub fn unmark_gone(&mut self, wid: Wid) {
        self.gone.remove(&wid);
    }

    /// A window's title may have changed (notification from its app).
    pub fn refresh_title(&mut self, wid: Wid) {
        if let Some(x) = self.wins.get(&wid) {
            let (pid, el) = (x.pid, x.el.clone());
            self.send(pid, Job::Title(wid, el));
        }
    }

    fn read_focus(&mut self) {
        let t = ax::now();
        if !self.focus_dirty && t - self.last_focus_read < 0.5 {
            return;
        }
        self.last_focus_read = t;
        self.focus_dirty = false;
        let Some(pid) = sky::front_pid() else { return };
        if self.sandbox.is_some_and(|s| s != pid) {
            self.focused = None;
            return;
        }
        if pid == self.self_pid || ax::is_slow(pid) {
            return;
        }
        self.ensure_app(pid);
        let app = ax::app(pid);
        match ax::attr_result(&app, "AXFocusedWindow") {
            Ok(w) => self.focused = ax::window_id(&w),
            Err(e) if e == kAXErrorCannotComplete => {} // slow: keep what we had
            Err(_) => self.focused = None,
        }
    }

    pub fn snapshot(&mut self) -> Snapshot {
        self.handle_messages();
        let t = ax::now();
        let spaces = sky::spaces();
        let mut active: Vec<u64> = spaces
            .iter()
            .filter(|s| s.is_current && s.desktop.is_some())
            .map(|s| s.id)
            .collect();
        active.sort_unstable();
        let native_space_changed = !self.last_spaces.is_empty() && active != self.last_spaces;
        self.last_spaces = active.clone();
        let mut seen = HashSet::new();
        let mut windows = vec![];
        let mut pending = vec![];
        let mut lookups: HashMap<i32, Vec<(Wid, CGRect)>> = HashMap::new();
        let listed: Vec<Wid> = active
            .iter()
            .flat_map(|sid| sky::space_windows(*sid))
            .collect();
        // a window marked gone has finished its close / minimize animation once the window
        // server stops showing it: drop the mark, and its element (if it ever comes back,
        // from the tray or the Dock, it is looked up fresh)
        let visible: HashSet<Wid> = listed.iter().copied().collect();
        let ended: Vec<Wid> = self
            .gone
            .keys()
            .copied()
            .filter(|w| !visible.contains(w))
            .collect();
        for w in ended {
            self.gone.remove(&w);
            self.wins.remove(&w);
        }
        for wid in listed {
            if let Some(&since) = self.gone.get(&wid) {
                if t - since < 1.5 {
                    seen.insert(wid);
                    continue;
                }
                // still on screen long after its element died: the app gave the
                // window a new element (seen with tray apps). Look it up again.
                self.gone.remove(&wid);
                self.wins.remove(&wid);
            }
            if !seen.insert(wid) || self.ignored.contains(&wid) {
                continue;
            }
            let pid = match self.pid_of.get(&wid) {
                Some(&p) => p,
                None => match sky::window_pid(wid) {
                    Some(p) => {
                        self.pid_of.insert(wid, p);
                        p
                    }
                    None => continue,
                },
            };
            if pid == self.self_pid || self.sandbox.is_some_and(|s| s != pid) {
                continue;
            }
            if let Some(x) = self.wins.get_mut(&wid) {
                let Some(b) = sky::window_bounds(wid) else {
                    continue;
                };
                x.bounds = Some(b);
                let app = self
                    .apps
                    .get(&pid)
                    .map(|a| a.name.clone())
                    .unwrap_or_default();
                windows.push(WinInfo {
                    wid,
                    pid,
                    app,
                    title: x.title.clone(),
                    bounds: to_rect(b),
                    kind: x.kind,
                });
                continue;
            }
            if let Some(&asked) = self.resolving.get(&wid) {
                if t - asked < 2.0 {
                    pending.push(wid);
                    continue;
                }
            }
            if let Some(&(retry, _)) = self.not_found.get(&wid) {
                if t < retry {
                    continue; // not managed meanwhile: no tile kept for it
                }
            }
            if ax::is_slow(pid) {
                continue;
            }
            let Some(b) = sky::window_bounds(wid) else {
                continue;
            };
            self.resolving.insert(wid, t);
            lookups.entry(pid).or_default().push((wid, b));
            pending.push(wid);
        }
        for (pid, frames) in lookups {
            let wids: Vec<Wid> = frames.iter().map(|&(w, _)| w).collect();
            if !self.send(pid, Job::Resolve(frames)) {
                for w in wids {
                    self.resolving.remove(&w);
                }
            }
        }
        if t - self.last_prune > 3.0 {
            self.last_prune = t;
            self.prune();
        }
        self.read_focus();
        if self.sandbox.is_some() && self.focused.is_some_and(|f| !self.wins.contains_key(&f)) {
            self.focused = None;
        }
        self.monitors_cache = monitors();
        let m = sky::mouse_location();
        Snapshot {
            now: t,
            monitors: self.monitors_cache.clone(),
            windows,
            pending,
            focused: self.focused,
            mouse_down: sky::mouse_button_down() || crate::mouse::dragging(),
            mouse: Point { x: m.x, y: m.y },
            native_space_changed,
            in_flight: self.inflight.keys().copied().collect(),
        }
    }

    /// Forget windows that no longer exist anywhere.
    fn prune(&mut self) {
        let mut cache: HashMap<Wid, bool> = HashMap::new();
        let mut alive = |w: &Wid| *cache.entry(*w).or_insert_with(|| sky::window_bounds(*w).is_some());
        self.wins.retain(|w, _| alive(w));
        self.pid_of.retain(|w, _| alive(w));
        self.not_found.retain(|w, _| alive(w));
        self.ignored.retain(|w| alive(w));
        self.resolving.retain(|w, _| alive(w));
        self.inflight.retain(|w, _| alive(w));
        self.sent_at.retain(|w, _| alive(w));
        // a minimized window comes back with Deminiaturized; a destroyed one vanishes. Keep
        // marks only while the window server still has the window.
        self.gone.retain(|w, _| alive(w));
        let live: HashSet<i32> = self.pid_of.values().copied().collect();
        let dead: Vec<i32> = self
            .apps
            .keys()
            .copied()
            .filter(|p| !live.contains(p) && unsafe { kill(*p, 0) } != 0)
            .collect();
        for p in dead {
            self.forget_app(p);
        }
    }

    pub fn frames_in_flight(&self) -> bool {
        !self.inflight.is_empty()
    }

    /// Carry out the model's effects. Never blocks on an app.
    pub fn apply(&mut self, fx: Vec<Effect>) {
        for e in fx {
            if let Some(sb) = self.sandbox {
                // never take focus from the user while testing; record it instead
                match e {
                    Effect::Lift { wid, pid, .. } if pid == sb => {
                        if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                            self.send(pid, Job::Raise(el));
                        }
                        continue;
                    }
                    Effect::Focus { wid, pid } | Effect::FocusNoRaise { wid, pid } if pid == sb => {
                        self.focused = Some(wid);
                        if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                            self.send(pid, Job::Raise(el));
                        }
                        continue;
                    }
                    Effect::Focus { .. }
                    | Effect::FocusNoRaise { .. }
                    | Effect::Lift { .. }
                    | Effect::FocusNothing
                    | Effect::Hook(_) => {
                        if matches!(e, Effect::FocusNothing) {
                            self.focused = None;
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            match e {
                Effect::Frame {
                    wid,
                    pid,
                    rect,
                    resize,
                } => {
                    let Some(x) = self.wins.get(&wid) else {
                        continue;
                    };
                    let el = x.el.clone();
                    // the frame it has now, unless a move is still on its way
                    let cur = (!self.inflight.contains_key(&wid))
                        .then_some(x.bounds)
                        .flatten()
                        .map(to_rect);
                    let cur_on_screen = cur.is_some_and(|c| {
                        let area = c.w.max(1.0) * c.h.max(1.0);
                        self.monitors_cache
                            .iter()
                            .map(|m| c.overlap_area(&m.frame))
                            .sum::<f64>()
                            >= area * 0.5
                    });
                    let plan = frame_plan(cur, rect, resize, cur_on_screen);
                    let r = CGRect {
                        origin: CGPoint {
                            x: rect.x,
                            y: rect.y,
                        },
                        size: CGSize {
                            width: rect.w,
                            height: rect.h,
                        },
                    };
                    self.seq += 1;
                    let seq = self.seq;
                    if self.send(
                        pid,
                        Job::Frame {
                            wid,
                            el,
                            rect: r,
                            plan,
                            seq,
                        },
                    ) {
                        self.inflight.insert(wid, seq);
                        self.sent_at.insert(wid, ax::now());
                    }
                }
                Effect::Focus { wid, pid } => {
                    FOCUS_GEN.fetch_add(1, Ordering::Release);
                    sky::focus_window(pid, wid);
                    self.focused = Some(wid);
                    self.focus_dirty = true;
                    if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                        self.send(pid, Job::Raise(el));
                    }
                }
                Effect::FocusNoRaise { wid, pid } => {
                    FOCUS_GEN.fetch_add(1, Ordering::Release);
                    let cur = self
                        .focused
                        .and_then(|f| self.wins.get(&f).map(|x| (x.pid, f)));
                    sky::focus_without_raise(pid, wid, cur);
                    self.focused = Some(wid);
                }
                Effect::Raise { wid, pid } => {
                    if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                        self.send(pid, Job::Raise(el));
                    }
                }
                Effect::Lift {
                    wid,
                    pid,
                    over,
                    back,
                } => {
                    if sky::popup_open() {
                        continue; // a menu is open: activating another app would close it
                    }
                    let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) else {
                        continue;
                    };
                    if LIFTING
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_err()
                    {
                        continue; // another lift is in flight; next pass will catch this one
                    }
                    let focus_gen = FOCUS_GEN.load(Ordering::Acquire);
                    // on the app's worker: it waits for the app, never the main loop
                    let back = back.map(|(bw, bpid)| (bpid, bw));
                    if self.send(
                        pid,
                        Job::Lift {
                            wid,
                            el,
                            over,
                            back,
                            focus_gen,
                            _guard: LiftGuard,
                        },
                    ) {
                        self.focused = Some(back.map_or(wid, |b| b.1));
                        self.focus_dirty = true;
                    }
                }
                Effect::Close { wid, pid } => {
                    if let Some(el) = self.wins.get(&wid).map(|x| x.el.clone()) {
                        self.send(pid, Job::Close(el));
                    }
                }
                Effect::FocusNothing => {
                    FOCUS_GEN.fetch_add(1, Ordering::Release);
                    // Finder with no window in front: the desktop has focus
                    let finder =
                        unsafe { tessel_pid_for_bundle(c"com.apple.finder".as_ptr() as *const u8) };
                    if finder > 0 {
                        sky::activate_without_windows(finder);
                    }
                    self.focus_dirty = true;
                }
                Effect::Hook(cmd) => crate::keys::spawn_shell(&cmd),
            }
        }
    }

    /// Before exit: apply frames synchronously (bounded), so nothing stays parked.
    pub fn apply_now(&mut self, fx: &[Effect]) {
        for e in fx {
            if let Effect::Frame {
                wid,
                pid,
                rect,
                resize,
            } = e
            {
                // slow apps too: bringing every parked window back matters more than a
                // quick exit (each call is bounded by the global AX timeout)
                let _ = pid;
                let Some(el) = self.wins.get(wid).map(|x| x.el.clone()) else {
                    continue;
                };
                ax::set_position(
                    &el,
                    CGPoint {
                        x: rect.x,
                        y: rect.y,
                    },
                );
                if *resize {
                    ax::set_size(
                        &el,
                        CGSize {
                            width: rect.w,
                            height: rect.h,
                        },
                    );
                }
            }
        }
    }

    pub fn debug(&self, wid: Wid) -> String {
        let pid = self.pid_of.get(&wid);
        let app = pid.and_then(|p| self.apps.get(p));
        format!(
            "wid {wid} pid {pid:?} app {:?} observed {:?} resolved {} title {:?} kind {:?} resolving {} not_found {:?} ignored {}\n",
            app.map(|a| a.name.as_str()),
            app.map(|a| a.observed),
            self.wins.contains_key(&wid),
            self.wins.get(&wid).map(|x| x.title.as_str()),
            self.wins.get(&wid).map(|x| x.kind),
            self.resolving.contains_key(&wid),
            self.not_found.get(&wid),
            self.ignored.contains(&wid),
        )
    }
}

/// `tessel rescue` (no daemon needed): move every window left in a hiding corner back
/// onto the main display.
pub fn rescue() -> usize {
    ax::set_global_timeout();
    let mons = monitors();
    let Some(main) = mons.first().cloned() else {
        return 0;
    };
    let mut n = 0;
    let mut by_pid: HashMap<i32, Vec<Wid>> = HashMap::new();
    for sp in sky::spaces().into_iter().filter(|s| s.is_current) {
        for w in sky::space_windows(sp.id) {
            let Some(b) = sky::window_bounds(w) else {
                continue;
            };
            let r = to_rect(b);
            let seen: f64 = mons.iter().map(|m| r.overlap_area(&m.frame)).sum();
            if seen < 0.1 * r.w * r.h {
                if let Some(pid) = sky::window_pid(w) {
                    by_pid.entry(pid).or_default().push(w);
                }
            }
        }
    }
    for (pid, wids) in by_pid {
        let app = ax::app(pid);
        let Ok(list) = ax::windows(&app) else {
            continue;
        };
        for el in list {
            if ax::window_id(&el).is_some_and(|w| wids.contains(&w)) {
                let v = main.visible;
                ax::set_position(
                    &el,
                    CGPoint {
                        x: v.x + 40.0 + 30.0 * (n % 10) as f64,
                        y: v.y + 40.0 + 30.0 * (n % 10) as f64,
                    },
                );
                n += 1;
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn no_callback(
        _o: AXObserverRef,
        _el: AXUIElementRef,
        _n: CFStringRef,
        _refcon: *mut std::ffi::c_void,
    ) {
    }

    /// A failed lookup whose window can't be retried now (hidden by its app, or the app
    /// is not responding) must not wake the main loop over and over.
    #[test]
    fn overdue_retry_does_not_wake_the_main_loop() {
        let mut p = Platform::new(no_callback);
        let snapshot_at = 100.0;
        p.not_found.insert(1, (99.0, 6));
        assert_eq!(p.next_retry_at(snapshot_at), None);
        // one that falls due after that snapshot still gets its pass on time
        p.not_found.insert(2, (100.015, 1));
        p.not_found.insert(3, (105.0, 6));
        assert_eq!(p.next_retry_at(snapshot_at), Some(100.015));
    }

    #[test]
    fn frame_plan_picks_minimal_safe_ax_calls() {
        let tile_l = rect(10.0, 43.0, 705.0, 879.0);
        let tile_r = rect(725.0, 43.0, 705.0, 879.0);
        let full = rect(10.0, 43.0, 1420.0, 879.0);
        let corner = rect(1439.0, 931.0, 705.0, 879.0);

        // Hide never resizes
        assert_eq!(frame_plan(Some(tile_l), corner, false, true), FramePlan::Pos);
        assert_eq!(frame_plan(None, corner, false, false), FramePlan::Pos);

        // Unknown / in-flight current frame uses the conservative 3-step sequence
        assert_eq!(frame_plan(None, tile_r, true, true), FramePlan::SizePosSize);

        // Unchanged size (workspace unhide or equal-tile swap): position only (1 AX call)
        assert_eq!(frame_plan(Some(corner), tile_l, true, false), FramePlan::Pos);
        assert_eq!(frame_plan(Some(tile_l), tile_r, true, true), FramePlan::Pos);

        // Unchanged origin (left tile resize or split): size only (1 AX call)
        assert_eq!(
            frame_plan(Some(tile_l), rect(10.0, 43.0, 745.0, 879.0), true, true),
            FramePlan::Size
        );
        assert_eq!(
            frame_plan(Some(full), tile_l, true, true),
            FramePlan::Size
        );

        // Growing/same on both axes + moved origin (zoom right tile, or unhide + grow):
        // move first, then resize (2 AX calls, 1 set_size)
        assert_eq!(
            frame_plan(Some(tile_r), full, true, true),
            FramePlan::PosThenSize
        );
        assert_eq!(
            frame_plan(Some(corner), full, true, false),
            FramePlan::PosThenSize
        );

        // Shrinking/same on both axes while on screen: shrink first, then move
        assert_eq!(
            frame_plan(Some(full), tile_r, true, true),
            FramePlan::SizeThenPos
        );
        // Shrinking from off-screen corner stays conservative
        assert_eq!(
            frame_plan(Some(rect(1439.0, 931.0, 1420.0, 879.0)), tile_r, true, false),
            FramePlan::SizePosSize
        );

        // Mixed grow + shrink across axes (e.g. horizontal split -> vertical split)
        let bottom = rect(10.0, 487.0, 1420.0, 434.0);
        assert_eq!(
            frame_plan(Some(bottom), tile_r, true, true),
            FramePlan::SizePosSize
        );

        // Sub-pixel drift where max_x exceeds 0.5 slack is never treated as a no-op
        assert_eq!(
            frame_plan(
                Some(rect(10.3, 43.0, 705.3, 879.0)),
                tile_l,
                true,
                true
            ),
            FramePlan::SizeThenPos
        );
    }
}

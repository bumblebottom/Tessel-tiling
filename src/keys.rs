//! Keyboard shortcuts (no skhd needed). `bind` lines in tesselrc:
//!
//!   bind alt-h focus west                     # a tessel command, run inside the daemon
//!   bind cmd-return exec open -na kitty       # a shell command (/bin/sh -c)
//!   bind ctrl-t app ^Firefox$ key cmd-t       # only in that app: send Cmd+T instead
//!
//! A combo is `[mods-]key`: mods are alt|cmd|ctrl|shift joined with `+` (shift+cmd-1).
//! Letters, digits and punctuation follow the current keyboard layout; named keys
//! (return, space, tab, escape, delete, left, f1..f20, ...) are fixed key codes.
//! A binding with `app <regex>` applies only while that app is frontmost; if none of a
//! combo's bindings apply, the key goes to the app as usual.
//!
//! The tap runs on its own thread, so a busy main loop can never stall typing: the
//! callback only looks the key up, then hands the action off (tessel commands to the
//! main loop, shell commands and synthetic keys to a short-lived thread).
use crate::cf::Cf;
use crate::config::{Matcher, MOD_ALT, MOD_CMD, MOD_CTRL, MOD_SHIFT};
use crate::ffi::*;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// Marks the key events tessel posts itself (`key` actions), so the tap lets them by.
const MAGIC: i64 = 0x007e_55e1;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// A tessel command line (`focus west`).
    Tessel(String),
    /// A shell command.
    Exec(String),
    /// Post this key combo to the frontmost app.
    Key(u64, String),
}

#[derive(Clone, Debug)]
pub struct Bind {
    pub mods: u64,
    pub key: String,
    pub app: Option<Matcher>,
    pub action: Action,
}

impl Bind {
    /// Whether holding the key repeats the action.
    pub fn repeats(&self) -> bool {
        match &self.action {
            Action::Tessel(c) => ["focus ", "swap ", "resize "].iter().any(|p| c.starts_with(p)),
            _ => false,
        }
    }
}

/// Commands a binding may run inside the daemon (checked when the config is read).
const COMMANDS: &[&str] = &[
    "focus", "swap", "resize", "float", "zoom", "split", "close", "send", "workspace",
    "desktop", "layout", "balance", "rotate", "mirror", "show", "reload",
];

/// Named keys: macOS virtual key codes (layout independent).
const NAMED: &[(&str, u16)] = &[
    ("return", 36), ("enter", 36), ("tab", 48), ("space", 49), ("delete", 51),
    ("backspace", 51), ("escape", 53), ("esc", 53), ("forwarddelete", 117),
    ("home", 115), ("end", 119), ("pageup", 116), ("pagedown", 121),
    ("left", 123), ("right", 124), ("down", 125), ("up", 126),
    ("f1", 122), ("f2", 120), ("f3", 99), ("f4", 118), ("f5", 96), ("f6", 97),
    ("f7", 98), ("f8", 100), ("f9", 101), ("f10", 109), ("f11", 103), ("f12", 111),
    ("f13", 105), ("f14", 107), ("f15", 113), ("f16", 106), ("f17", 64), ("f18", 79),
    ("f19", 80), ("f20", 90),
    // punctuation by name (also accepted as the character itself)
    ("minus", 27), ("equal", 24), ("leftbracket", 33), ("rightbracket", 30),
    ("semicolon", 41), ("quote", 39), ("comma", 43), ("period", 47), ("slash", 44),
    ("backslash", 42), ("grave", 50),
];

/// ANSI (US) positions of the printable keys: the fallback when the current layout
/// has no key for a character.
const ANSI: &[(char, u16)] = &[
    ('a', 0), ('s', 1), ('d', 2), ('f', 3), ('h', 4), ('g', 5), ('z', 6), ('x', 7),
    ('c', 8), ('v', 9), ('b', 11), ('q', 12), ('w', 13), ('e', 14), ('r', 15),
    ('y', 16), ('t', 17), ('1', 18), ('2', 19), ('3', 20), ('4', 21), ('6', 22),
    ('5', 23), ('=', 24), ('9', 25), ('7', 26), ('-', 27), ('8', 28), ('0', 29),
    (']', 30), ('o', 31), ('u', 32), ('[', 33), ('i', 34), ('p', 35), ('l', 37),
    ('j', 38), ('\'', 39), ('k', 40), (';', 41), ('\\', 42), (',', 43), ('/', 44),
    ('n', 45), ('m', 46), ('.', 47), ('`', 50),
];

fn mod_bit(s: &str) -> Option<u64> {
    Some(match s {
        "alt" | "opt" | "option" => MOD_ALT,
        "cmd" | "command" => MOD_CMD,
        "ctrl" | "control" => MOD_CTRL,
        "shift" => MOD_SHIFT,
        _ => return None,
    })
}

/// `shift+cmd-1` -> (mods, "1"). The key name is lowercased.
pub fn parse_combo(s: &str) -> Result<(u64, String), String> {
    let (mods, key) = match s.split_once('-') {
        Some((m, k)) if !m.is_empty() => {
            let mods = m.split('+').try_fold(0u64, |acc, p| {
                mod_bit(p).map(|b| acc | b).ok_or(format!("unknown modifier {p:?} in {s:?}"))
            })?;
            (mods, k)
        }
        _ => (0, s),
    };
    let key = key.to_lowercase();
    if key.is_empty() {
        return Err(format!("key missing in {s:?}"));
    }
    if ansi_code(&key).is_none() && !NAMED.iter().any(|(n, _)| *n == key) {
        return Err(format!("unknown key {key:?} in {s:?}"));
    }
    Ok((mods, key))
}

fn ansi_code(key: &str) -> Option<u16> {
    let mut it = key.chars();
    let c = it.next()?;
    if it.next().is_some() {
        return None;
    }
    ANSI.iter().find(|(k, _)| *k == c).map(|(_, v)| *v)
}

/// Whitespace-separated words with their byte offsets (an exec command is taken from
/// the line as written: spacing and quotes intact).
fn tokens(s: &str) -> Vec<(usize, &str)> {
    let mut out = vec![];
    let mut start = None;
    for (i, c) in s.char_indices() {
        match (c.is_whitespace(), start) {
            (true, Some(b)) => {
                out.push((b, &s[b..i]));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(b) = start {
        out.push((b, &s[b..]));
    }
    out
}

/// Whether a bind line's action is `exec` (its rest is a shell command, comments and all).
pub fn is_exec(s: &str) -> bool {
    let t = tokens(s);
    let at = if t.get(1).map(|w| w.1) == Some("app") { 3 } else { 1 };
    t.get(at).map(|w| w.1) == Some("exec")
}

/// `<combo> [app <regex>] <action>` (the text after `bind`).
pub fn parse_bind(s: &str) -> Result<Bind, String> {
    let toks = tokens(s);
    let combo = toks.first().ok_or("bind: key combo missing")?.1;
    let (mods, key) = parse_combo(combo)?;
    let mut rest: Vec<(usize, &str)> = toks[1..].to_vec();
    let mut app = None;
    if rest.first().map(|w| w.1) == Some("app") {
        let pat = rest.get(1).ok_or("bind: app regex missing")?.1;
        app = Some(Matcher::parse(pat)?);
        rest.drain(..2);
    }
    let words: Vec<&str> = rest.iter().map(|w| w.1).collect();
    let action = match words.first().copied() {
        None => return Err(format!("bind {combo}: action missing")),
        Some("exec") => {
            let cmd = rest.get(1).map(|w| s[w.0..].trim_end()).unwrap_or("");
            if cmd.is_empty() {
                return Err(format!("bind {combo}: exec needs a command"));
            }
            Action::Exec(cmd.to_string())
        }
        Some("key") => {
            let target = words.get(1).ok_or(format!("bind {combo}: key needs a combo"))?;
            let (m, k) = parse_combo(target)?;
            Action::Key(m, k)
        }
        Some(cmd) => {
            // `tessel focus west` reads the same as skhd's line did
            let words = if cmd == "tessel" { &words[1..] } else { &words[..] };
            match words.first() {
                Some(w) if COMMANDS.contains(w) => Action::Tessel(words.join(" ")),
                Some(w) => return Err(format!("bind {combo}: unknown command {w:?} (shell commands need exec)")),
                None => return Err(format!("bind {combo}: action missing")),
            }
        }
    };
    Ok(Bind { mods, key, app, action })
}

pub fn combo_name(mods: u64, key: &str) -> String {
    let mut s = String::new();
    for (bit, name) in [(MOD_SHIFT, "shift"), (MOD_CTRL, "ctrl"), (MOD_ALT, "alt"), (MOD_CMD, "cmd")] {
        if mods & bit != 0 {
            if !s.is_empty() {
                s.push('+');
            }
            s.push_str(name);
        }
    }
    if s.is_empty() {
        key.to_string()
    } else {
        format!("{s}-{key}")
    }
}

// ---------------------------------------------------------------- live table

struct Entry {
    bind: Bind,
    /// Key code of a `key` action's target, resolved on the main thread.
    send: Option<u16>,
    hits: AtomicUsize,
}

type Table = HashMap<(u16, u64), Vec<Arc<Entry>>>;
static TABLE: RwLock<Option<Table>> = RwLock::new(None);
static TAP: AtomicUsize = AtomicUsize::new(0);
/// Key presses the tap has seen (for `tessel keys`: proves the tap is alive).
static SEEN: AtomicUsize = AtomicUsize::new(0);
/// Where tessel commands go (the daemon queues them for its main loop).
static RUN: Mutex<Option<fn(String)>> = Mutex::new(None);
/// PATH for shell commands (launchd gives the daemon only the system dirs).
static PATH: RwLock<String> = RwLock::new(String::new());

extern "C" {
    fn tessel_frontmost(buf: *mut u8, len: i32) -> i32;
    fn tessel_keycode_for_char(ch: u32) -> i32;
}

/// Key code on the current layout. Main thread (reads the input source).
fn keycode(key: &str) -> Option<u16> {
    if let Some((_, c)) = NAMED.iter().find(|(n, _)| *n == key) {
        return Some(*c);
    }
    let ch = key.chars().next()?;
    let c = unsafe { tessel_keycode_for_char(ch as u32) };
    if c >= 0 {
        return Some(c as u16);
    }
    ansi_code(key)
}

/// Install a new set of bindings (config load / reload / keyboard layout change).
/// Main thread.
pub fn set(binds: &[Bind]) {
    if PATH.read().unwrap().is_empty() {
        let home = std::env::var("HOME").unwrap_or_default();
        *PATH.write().unwrap() = format!(
            "{home}/.local/bin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:{}",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin:/usr/sbin:/sbin".into())
        );
    }
    let mut t: Table = HashMap::new();
    for b in binds {
        let Some(code) = keycode(&b.key) else {
            crate::log(format!("keys: no key for {:?} on this keyboard layout", b.key));
            continue;
        };
        let send = match &b.action {
            Action::Key(_, k) => match keycode(k) {
                Some(c) => Some(c),
                None => {
                    crate::log(format!("keys: no key for {k:?} on this keyboard layout"));
                    continue;
                }
            },
            _ => None,
        };
        t.entry((code, b.mods)).or_default().push(Arc::new(Entry {
            bind: b.clone(),
            send,
            hits: AtomicUsize::new(0),
        }));
    }
    *TABLE.write().unwrap() = Some(t);
}

/// `tessel keys`: every binding with how often it fired since the last reload.
pub fn listing() -> String {
    let g = TABLE.read().unwrap();
    let Some(t) = g.as_ref() else {
        return "no bindings loaded\n".into();
    };
    let mut rows: Vec<(String, String)> = t
        .values()
        .flatten()
        .map(|e| {
            let b = &e.bind;
            let app = b.app.as_ref().map(|m| format!(" app {m}")).unwrap_or_default();
            let act = match &b.action {
                Action::Tessel(c) => c.clone(),
                Action::Exec(c) => format!("exec {c}"),
                Action::Key(m, k) => format!("key {}", combo_name(*m, k)),
            };
            let line = format!("{}{}  {}", combo_name(b.mods, &b.key), app, act);
            (line, format!("{:>5}", e.hits.load(Ordering::Relaxed)))
        })
        .collect();
    rows.sort();
    let mut s = if TAP.load(Ordering::SeqCst) == 0 {
        "the keyboard tap is not running (see /tmp/tessel.log): shortcuts are off\n".to_string()
    } else {
        format!("{} key presses seen\n", SEEN.load(Ordering::Relaxed))
    };
    for (line, hits) in rows {
        s.push_str(&format!("{hits}  {line}\n"));
    }
    s
}

fn frontmost() -> String {
    let mut buf = [0u8; 256];
    let n = unsafe { tessel_frontmost(buf.as_mut_ptr(), buf.len() as i32) }.max(0) as usize;
    String::from_utf8_lossy(&buf[..n.min(buf.len())]).into_owned()
}

extern "C" fn callback(
    _proxy: *const c_void,
    ty: u32,
    event: CFTypeRef,
    _refcon: *mut c_void,
) -> CFTypeRef {
    if ty == kCGEventTapDisabledByTimeout || ty == kCGEventTapDisabledByUserInput {
        let tap = TAP.load(Ordering::SeqCst);
        if tap != 0 {
            unsafe { CGEventTapEnable(tap as CFTypeRef, true) };
        }
        return event;
    }
    if ty != kCGEventKeyDown {
        return event;
    }
    SEEN.fetch_add(1, Ordering::Relaxed);
    unsafe {
        if CGEventGetIntegerValueField(event, kCGEventSourceUserData) == MAGIC {
            return event; // our own `key` action
        }
        let code = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode) as u16;
        let mods = CGEventGetFlags(event) & (MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_CMD);
        let entry = {
            let g = TABLE.read().unwrap();
            let Some(list) = g.as_ref().and_then(|t| t.get(&(code, mods))) else {
                return event;
            };
            let front = if list.iter().any(|e| e.bind.app.is_some()) {
                frontmost()
            } else {
                String::new()
            };
            // an app's own binding wins over a general one, whatever the file order
            match list
                .iter()
                .find(|e| e.bind.app.as_ref().is_some_and(|m| m.matches(&front)))
                .or_else(|| list.iter().find(|e| e.bind.app.is_none()))
            {
                Some(e) => e.clone(),
                None => return event, // not for this app: let it through
            }
        };
        let repeat = CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat) != 0;
        // a held key repeats only moves (resize, focus, swap): never a close, a toggle,
        // a workspace switch or a launch
        if repeat && !entry.bind.repeats() {
            return std::ptr::null();
        }
        entry.hits.fetch_add(1, Ordering::Relaxed);
        dispatch(&entry);
    }
    std::ptr::null() // swallowed: the app never sees a bound key
}

fn dispatch(e: &Entry) {
    match &e.bind.action {
        Action::Tessel(cmd) => {
            if let Some(run) = *RUN.lock().unwrap() {
                run(cmd.clone());
            }
        }
        Action::Exec(cmd) => spawn_shell(cmd),
        Action::Key(mods, _) => {
            if let Some(code) = e.send {
                let mods = *mods;
                std::thread::spawn(move || post_key(code, mods));
            }
        }
    }
}

/// Run a shell command without waiting (key bindings and hooks). It gets ~/.local/bin
/// and Homebrew on PATH, its own process group (apps it starts, such as kitty, must
/// outlive a tessel restart: launchd kills tessel's group), and the log as stderr.
pub fn spawn_shell(cmd: &str) {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let path = PATH.read().unwrap().clone();
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg(cmd).stdin(Stdio::null()).stdout(Stdio::null()).process_group(0);
    if !path.is_empty() {
        c.env("PATH", path);
    }
    match c.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait()); // reap
        }
        Err(e) => crate::log(format!("cannot run {cmd:?}: {e}")),
    }
}

fn post_key(code: u16, mods: u64) {
    unsafe {
        for down in [true, false] {
            let Some(e) = Cf::own(CGEventCreateKeyboardEvent(std::ptr::null(), code, down)) else {
                return;
            };
            CGEventSetFlags(e.0, mods);
            CGEventSetIntegerValueField(e.0, kCGEventSourceUserData, MAGIC);
            CGEventPost(0 /* kCGHIDEventTap */, e.0);
        }
    }
}

extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
}

/// Keyboard taps also need Input Monitoring (mouse taps don't). Asks for it once
/// (the system shows its prompt only the first time). Returns whether it's granted.
pub fn input_monitoring(ask: bool) -> bool {
    unsafe { CGPreflightListenEventAccess() || (ask && CGRequestListenEventAccess()) }
}

/// Start the keyboard tap on its own thread. `run` receives tessel commands (any
/// thread; it must hand them to the main loop). Returns false if the tap cannot be
/// created (no Accessibility).
pub fn install(run: fn(String)) -> bool {
    *RUN.lock().unwrap() = Some(run);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let mask = 1u64 << kCGEventKeyDown;
        // kCGSessionEventTap = 1, kCGHeadInsertEventTap = 0, kCGEventTapOptionDefault = 0
        let Some(tap) = Cf::own(CGEventTapCreate(1, 0, 0, mask, callback, std::ptr::null_mut()))
        else {
            let _ = tx.send(false);
            return;
        };
        let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap.0, 0);
        CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
        CGEventTapEnable(tap.0, true);
        TAP.store(tap.0 as usize, Ordering::SeqCst);
        let _ = tx.send(true);
        CFRunLoopRun();
        drop(tap);
    });
    rx.recv().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        assert_eq!(parse_combo("alt-h").unwrap(), (MOD_ALT, "h".into()));
        assert_eq!(parse_combo("shift+cmd-1").unwrap(), (MOD_SHIFT | MOD_CMD, "1".into()));
        assert_eq!(parse_combo("cmd-Return").unwrap(), (MOD_CMD, "return".into()));
        assert_eq!(parse_combo("cmd--").unwrap(), (MOD_CMD, "-".into()));
        assert_eq!(parse_combo("f19").unwrap(), (0, "f19".into()));
        assert_eq!(parse_combo("-").unwrap(), (0, "-".into()));
        assert!(parse_combo("hyper-h").is_err());
        assert!(parse_combo("alt-").is_err());
        assert!(parse_combo("alt-nope").is_err());
        assert_eq!(combo_name(MOD_CMD | MOD_SHIFT, "l"), "shift+cmd-l");
    }

    #[test]
    fn binds() {
        let b = parse_bind("alt-h focus west").unwrap();
        assert_eq!(b.action, Action::Tessel("focus west".into()));
        let b = parse_bind("alt-h tessel resize east 40").unwrap();
        assert_eq!(b.action, Action::Tessel("resize east 40".into()));
        let b = parse_bind("cmd-return exec  kitty  --single-instance -d ~").unwrap();
        assert_eq!(b.action, Action::Exec("kitty  --single-instance -d ~".into()));
        let b = parse_bind("ctrl-t app (?i)^firefox$ key cmd-t").unwrap();
        assert_eq!(b.action, Action::Key(MOD_CMD, "t".into()));
        assert!(b.app.unwrap().matches("Firefox"));
        assert!(parse_bind("alt-h open ~").is_err()); // shell commands need exec
        assert!(parse_bind("alt-h").is_err());
        assert!(parse_bind("alt-h exec").is_err());
        assert!(parse_bind("alt-h app").is_err());
        // tabs, and the command kept exactly as written
        let b = parse_bind("cmd-e\texec\topen  'a b' # not a comment").unwrap();
        assert_eq!(b.action, Action::Exec("open  'a b' # not a comment".into()));
        assert!(is_exec("cmd-e exec open ~") && is_exec("ctrl-t app ^X$ exec y"));
        assert!(!is_exec("alt-h focus west # exec later") && !is_exec("alt-h"));
    }

    #[test]
    fn only_moves_repeat_when_held() {
        for (line, rep) in [
            ("alt-h focus west", true),
            ("ctrl+alt-h resize west 40", true),
            ("shift+alt-h swap west", true),
            ("cmd-w close", false),
            ("alt-f zoom", false),
            ("cmd-1 workspace 1", false),
            ("alt-space layout toggle-float", false),
            ("cmd-return exec kitty", false),
            ("ctrl-t key cmd-t", false),
        ] {
            assert_eq!(parse_bind(line).unwrap().repeats(), rep, "{line}");
        }
    }

    #[test]
    fn duplicate_bindings_are_reported() {
        let (c, errs) = crate::config::Config::parse(
            "bind alt-h focus west\nbind alt-h focus east\nbind ctrl-t app ^A$ key cmd-t\nbind ctrl-t key cmd-n\n",
        );
        assert_eq!(errs.len(), 1, "{errs:?}"); // the app-specific + general pair is fine
        assert_eq!(c.binds.len(), 4);
    }
}

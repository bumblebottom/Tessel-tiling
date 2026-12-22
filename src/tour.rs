//! `tessel tour`: an interactive walk-through for new users. Each step explains a
//! feature, shows the user's own shortcuts for it (from `tessel keys`), and waits until
//! the daemon reports that they tried it (binding hit counts, workspace changes, window
//! counts, mouse grabs). Enter skips a step; q quits.
use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::Duration;

/// What finishes a step.
enum Wait {
    /// Only Enter (reading).
    Enter,
    /// At least this many windows on the starting workspace.
    Windows(usize),
    /// Shortcut presses whose action starts with one of these, this many times.
    Hits(&'static [&'static str], usize),
    /// Leave the starting workspace, then come back to it.
    AwayAndBack,
    /// A modifier-drag with the mouse.
    Grab,
}

struct Step {
    title: &'static str,
    text: &'static str,
    /// Shortcuts to show: actions starting with these.
    show: &'static [&'static str],
    /// Shown when none of `show` is bound.
    fallback: &'static str,
    wait: Wait,
    /// The instruction line (what to do now).
    todo: &'static str,
}

const STEPS: &[Step] = &[
    Step {
        title: "Tiling",
        text: "\
tessel arranges the windows of a workspace like Hyprland's dwindle layout: each new
window splits the focused tile in two, along its longer side. Tiles never overlap and
never leave gaps. If an app can't shrink as far as its tile, tessel learns its minimum
size and moves the split instead. Dialogs, sheets, windows that can't be resized
(Calculator) and windows matching `float` rules stay floating.",
        show: &["exec open"],
        fallback: "Open windows the usual way (Cmd+N in most apps).",
        wait: Wait::Windows(3),
        todo: "Open windows until this workspace has at least 3, and watch them tile.",
    },
    Step {
        title: "Moving focus",
        text: "\
Focus moves to the neighbouring tile in a direction. From a tile it only goes to other
tiles; floating windows are reached when no tile lies that way.",
        show: &["focus "],
        fallback: "Run `tessel focus west|east|north|south`.",
        wait: Wait::Hits(&["focus "], 2),
        todo: "Move focus around a couple of times (this terminal keeps listening).",
    },
    Step {
        title: "Swapping windows",
        text: "\
Swap exchanges the focused window with its neighbour; focus stays on the window you
moved. With the mouse, dragging a tiled window onto another tile swaps them too.",
        show: &["swap "],
        fallback: "Run `tessel swap west|east|north|south`.",
        wait: Wait::Hits(&["swap "], 1),
        todo: "Swap a window with its neighbour.",
    },
    Step {
        title: "Resizing",
        text: "\
Resize moves the focused tile's edge on that side; its neighbours give way. Dragging a
tile's edge with the mouse adjusts the split the same way.",
        show: &["resize "],
        fallback: "Run `tessel resize west|east|north|south [px]`.",
        wait: Wait::Hits(&["resize "], 1),
        todo: "Resize a tile (hold the keys to keep going).",
    },
    Step {
        title: "Splits",
        text: "\
`split` flips the focused pair between side by side and stacked, `rotate` turns the
whole tree, `mirror` flips it, and `balance` resets every split to equal sizes.",
        show: &["split", "rotate", "balance", "mirror"],
        fallback: "Run `tessel split`, `tessel rotate` or `tessel balance`.",
        wait: Wait::Hits(&["split", "rotate", "balance", "mirror"], 1),
        todo: "Try split, rotate or balance.",
    },
    Step {
        title: "Zoom",
        text: "\
Zoom makes the focused window fill the screen area, on top of the layout. The same
key puts it back.",
        show: &["zoom"],
        fallback: "Run `tessel zoom` (twice to undo).",
        wait: Wait::Hits(&["zoom"], 2),
        todo: "Zoom a window, then zoom it back.",
    },
    Step {
        title: "Floating windows",
        text: "\
`float` takes the focused window out of the layout (centred at half size) or puts it
back. Windows that can't be resized always float. With the mouse modifier held you
can drag floating windows anywhere and resize them from any corner.",
        show: &["float"],
        fallback: "Run `tessel float` (twice to undo).",
        wait: Wait::Hits(&["float"], 2),
        todo: "Float a window, then tile it again.",
    },
    Step {
        title: "Workspace layouts",
        text: "\
Each workspace has a layout: dwindle (tiling), stack (every window full size; focus
cycles through them) or float (tessel leaves the windows alone).",
        show: &["layout "],
        fallback: "Run `tessel layout toggle-stack` or `tessel layout toggle-float` (twice).",
        wait: Wait::Hits(&["layout "], 2),
        todo: "Switch this workspace's layout, then switch it back.",
    },
    Step {
        title: "Workspaces",
        text: "\
Workspaces are tessel's own, not macOS desktops: switching is instant, with no slide
animation. Windows of hidden workspaces are parked in a screen corner, and quitting
tessel brings them all back. Cmd+Tab or the Dock to a window on another workspace takes
you there. `workspace back` returns to the previous one.",
        show: &["workspace ", "desktop "],
        fallback: "Run `tessel workspace 2`, then `tessel workspace back`.",
        wait: Wait::AwayAndBack,
        todo: "Switch to another workspace, then come back here.",
    },
    Step {
        title: "Sending windows",
        text: "\
`send N` moves the focused window to workspace N and you stay where you are (like
Hyprland's movetoworkspacesilent). `tessel send N --follow` takes you with it.",
        show: &["send "],
        fallback: "Run `tessel send 2` on another window.",
        wait: Wait::Hits(&["send "], 1),
        todo: "Focus another window and send it to another workspace (then go get it).",
    },
    Step {
        title: "The mouse",
        text: "\
Hold the mouse modifier and drag anywhere in a window to move it, or right-drag to
resize it. Dropping a tile on another swaps them. `focus_follows_mouse on` in the
config focuses the window under the pointer without raising it.",
        show: &[],
        fallback: "",
        wait: Wait::Grab,
        todo: "Hold the modifier and drag a window.",
    },
    Step {
        title: "Your config",
        text: "\
Everything lives in ~/.config/tessel/tesselrc: `tessel edit` opens it, and tessel
applies your changes each time you save.
  bind opt-h focus west                   a shortcut for a tessel command
  bind opt-return exec open -na Terminal  a shortcut for a shell command
  bind ctrl-t app ^Firefox$ key cmd-t     only in one app: send another key
  float app ^Calculator$                  always float an app (or `title <regex>`)
  gap 10 / padding 10 10 10 10            spacing between windows / at the edges
  on_workspace_change <command>           run something after every switch
`tessel keys` lists your shortcuts with how often each fired; `tessel bind` and
`tessel unbind` try one out until the next reload.",
        show: &[],
        fallback: "",
        wait: Wait::Enter,
        todo: "Press Enter to continue.",
    },
    Step {
        title: "When something goes wrong",
        text: "\
These commands help:
  tessel query          workspaces, layout trees and windows
  tessel debug <id>     why one window is where it is
  tessel rescue         bring windows stuck in a corner back on screen
  /tmp/tessel.log       the log
Stopping tessel always brings every parked window back:
  launchctl bootout gui/$(id -u)/io.github.bumblebottom.tessel
Run `tessel tour` again any time.",
        show: &[],
        fallback: "",
        wait: Wait::Enter,
        todo: "Press Enter to finish.",
    },
];

struct Ui {
    color: bool,
}

impl Ui {
    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
    fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    fn green(&self, s: &str) -> String {
        self.paint("32", s)
    }
}

/// `shift+opt-h` -> `Shift+Option+H`.
fn pretty(combo: &str) -> String {
    let (mods, key) = match combo.split_once('-') {
        Some((m, k)) if !m.is_empty() && !k.is_empty() => (m, k),
        _ => ("", combo),
    };
    let key = match key {
        k if k.chars().count() == 1 => k.to_uppercase(),
        "return" => "Return".into(),
        "space" => "Space".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        k => {
            let mut c = k.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
    };
    let mut out: Vec<String> = mods
        .split('+')
        .filter(|m| !m.is_empty())
        .map(|m| match m {
            "alt" | "opt" | "option" => "Option".to_string(),
            "cmd" => "Cmd".to_string(),
            "ctrl" => "Ctrl".to_string(),
            "shift" => "Shift".to_string(),
            o => o.to_string(),
        })
        .collect();
    out.push(key);
    out.join("+")
}

/// A binding as `tessel keys` prints it: hits, combo, action.
struct Binding {
    hits: usize,
    combo: String,
    action: String,
}

fn parse_bindings(text: &str) -> Vec<Binding> {
    // First line is always a header ("N key presses seen", "no bindings loaded", or tap-off note).
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let hits = w.next()?.parse().ok()?;
            let combo = w.next()?.to_string();
            if combo.contains(':') {
                return None; // a mode's binding (resize:h): the tour shows the normal ones
            }
            let mut rest: Vec<&str> = w.collect();
            if rest.first() == Some(&"app") {
                rest.drain(..2.min(rest.len()));
            }
            Some(Binding { hits, combo, action: rest.join(" ") })
        })
        .collect()
}

fn keys_output() -> Option<String> {
    crate::request("keys")?.ok()
}

fn tap_off_header(text: &str) -> bool {
    text.lines().next().is_some_and(|l| l.contains("not running"))
}

fn bindings() -> Option<Vec<Binding>> {
    Some(parse_bindings(&keys_output()?))
}

fn hits(prefixes: &[&str]) -> Option<usize> {
    Some(
        bindings()?
            .iter()
            .filter(|b| prefixes.iter().any(|p| b.action.starts_with(p)))
            .map(|b| b.hits)
            .sum(),
    )
}

/// (active workspace, windows on each workspace).
fn workspaces() -> Option<(usize, BTreeMap<usize, usize>)> {
    let text = crate::request("workspaces")?.ok()?;
    let (mut active, mut cur, mut counts) = (0, 0, BTreeMap::new());
    for l in text.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        match f.first() {
            Some(&"workspace") => {
                cur = f.get(1).and_then(|n| n.parse().ok()).unwrap_or(0);
                counts.entry(cur).or_insert(0);
                if f.get(2) == Some(&"1") {
                    active = cur;
                }
            }
            Some(&"window") => *counts.entry(cur).or_insert(0) += 1,
            _ => {}
        }
    }
    Some((active, counts))
}

fn grabs() -> Option<usize> {
    let t = crate::request("counters")?.ok()?;
    Some(
        t.split_whitespace()
            .nth(1)
            .and_then(|n| n.parse().ok())
            .unwrap_or(0),
    )
}

fn truncate_action(action: &str, max: usize) -> String {
    if action.chars().count() > max {
        let prefix: String = action.chars().take(max.saturating_sub(1)).collect();
        format!("{prefix}…")
    } else {
        action.to_string()
    }
}

/// The shortcuts for a step, grouped by action: "focus west   Option+H  Option+←".
fn shortcut_lines(ui: &Ui, prefixes: &[&str]) -> Vec<String> {
    let mut by_action: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for b in bindings().unwrap_or_default() {
        if prefixes.iter().any(|p| b.action.starts_with(p)) {
            by_action.entry(b.action).or_default().push(pretty(&b.combo));
        }
    }
    let width = by_action
        .keys()
        .map(|a| a.chars().count())
        .max()
        .unwrap_or(0)
        .min(40);
    by_action
        .into_iter()
        .take(12)
        .map(|(action, combos)| {
            let action = truncate_action(&action, 40);
            format!("    {:width$}  {}", action, ui.bold(&combos.join("  ")))
        })
        .collect()
}

enum Input {
    Enter,
    Quit,
}

fn stdin_lines() -> Receiver<Input> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let msg = if line.trim().eq_ignore_ascii_case("q") { Input::Quit } else { Input::Enter };
            if tx.send(msg).is_err() {
                break;
            }
        }
        let _ = tx.send(Input::Quit); // stdin closed
    });
    rx
}

/// Wait for a step. Returns false if the user quit.
fn wait(step: &Step, input: &Receiver<Input>, ui: &Ui) -> bool {
    let home = workspaces().map(|w| w.0).unwrap_or(1);
    let mut start_hits = match step.wait {
        Wait::Hits(p, _) => hits(p).unwrap_or(0),
        _ => 0,
    };
    let start_grabs = grabs().unwrap_or(0);
    let mut left_home = false;
    loop {
        match input.try_recv() {
            Ok(Input::Enter) => return true,
            Ok(Input::Quit) | Err(TryRecvError::Disconnected) => return false,
            Err(TryRecvError::Empty) => {}
        }
        let status = match step.wait {
            Wait::Enter => crate::request("counters").map(|_| false),
            Wait::Windows(n) => {
                workspaces().map(|(_, c)| c.get(&home).copied().unwrap_or(0) >= n)
            }
            Wait::Hits(p, n) => hits(p).map(|cur| {
                // `tessel reload` resets hit counters to 0: track the lower baseline
                start_hits = start_hits.min(cur);
                cur >= start_hits + n
            }),
            Wait::AwayAndBack => workspaces().map(|(active, _)| {
                if active != home {
                    left_home = true;
                    false
                } else {
                    left_home
                }
            }),
            Wait::Grab => grabs().map(|g| g > start_grabs),
        };
        match status {
            None => {
                println!("  tessel stopped running; see /tmp/tessel.log");
                return false;
            }
            Some(true) => {
                println!("  {}", ui.green("✓ nice"));
                std::thread::sleep(Duration::from_millis(600));
                return true;
            }
            Some(false) => {}
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

pub fn run() {
    let ui = Ui {
        color: std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
    };
    if crate::request("query").is_none() {
        println!("tessel isn't running yet.");
        println!("  - Allow Tessel in System Settings > Privacy & Security > Accessibility");
        println!("    (and Input Monitoring if asked); it starts by itself a few seconds later.");
        println!("  - Or start it: ./install.sh. Details in /tmp/tessel.log.");
        std::process::exit(2);
    }
    let (cfg, _) = crate::config::Config::load();
    println!();
    println!("{}", ui.bold("Welcome to tessel"));
    println!(
        "{}",
        ui.dim("This tour shows each feature and waits until you've tried it. Your own shortcuts")
    );
    println!(
        "{}",
        ui.dim("are read from your config. Press Enter to skip a step, or q then Enter to quit.")
    );
    if let Some(keys_text) = keys_output() {
        if tap_off_header(&keys_text) {
            println!();
            println!("Keyboard shortcuts are off (the keyboard tap is not running):");
            println!("  Allow Tessel in System Settings > Privacy & Security > Input Monitoring,");
            println!("  then run `tessel reload` (or restart tessel) and start the tour again.");
        } else if parse_bindings(&keys_text).is_empty() {
            println!();
            println!("You have no keyboard shortcuts yet: add `bind` lines to ~/.config/tessel/tesselrc");
            println!("(see config/tesselrc.example), run `tessel reload`, then start the tour again.");
        }
    }
    let input = stdin_lines();
    let total = STEPS.len();
    for (i, step) in STEPS.iter().enumerate() {
        println!();
        println!("{} {}", ui.dim(&format!("[{}/{total}]", i + 1)), ui.bold(step.title));
        println!("{}", step.text);
        if matches!(step.wait, Wait::Grab) {
            let m = cfg.mouse_modifier;
            if m == 0 {
                println!();
                println!("  Mouse dragging is off. Turn it on with `mouse_modifier opt` in your config.");
                println!("  {}", ui.dim("Press Enter to continue."));
                if !wait(&Step { wait: Wait::Enter, ..*step }, &input, &ui) {
                    return;
                }
                continue;
            }
            let name = crate::keys::combo_name(m, "x");
            println!();
            println!("  Your modifier: {}", ui.bold(&pretty(&name).replace("+X", "")));
        } else if !step.show.is_empty() {
            let lines = shortcut_lines(&ui, step.show);
            println!();
            if lines.is_empty() {
                println!("  {}", step.fallback);
            } else {
                println!("  Your shortcuts:");
                for l in lines {
                    println!("{l}");
                }
            }
        }
        println!();
        print!("  → {}", step.todo);
        if !matches!(step.wait, Wait::Enter) {
            print!(" {}", ui.dim("(Enter to skip)"));
        }
        println!();
        let _ = std::io::stdout().flush();
        if !wait(step, &input, &ui) {
            println!("Tour stopped. Run `tessel tour` to start again.");
            return;
        }
    }
    println!();
    println!("{}", ui.bold("That's everything. Enjoy tessel!"));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pretty_combos() {
        assert_eq!(pretty("shift+opt-h"), "Shift+Option+H");
        assert_eq!(pretty("alt-return"), "Option+Return");
        assert_eq!(pretty("cmd-left"), "Cmd+←");
        assert_eq!(pretty("f13"), "F13");
        assert_eq!(pretty("cmd--"), "Cmd+-");
    }

    #[test]
    fn parse_bindings_skips_header() {
        assert!(parse_bindings("0 key presses seen\n").is_empty());
        assert!(parse_bindings("no bindings loaded\n").is_empty());
        let bs = parse_bindings(
            "42 key presses seen\n    3  alt-h  focus west\n    0  ctrl-t app ^Firefox$  key cmd-t\n",
        );
        assert_eq!(bs.len(), 2);
        assert_eq!(bs[0].hits, 3);
        assert_eq!(bs[0].combo, "alt-h");
        assert_eq!(bs[0].action, "focus west");
        assert_eq!(bs[1].action, "key cmd-t");
    }

    #[test]
    fn tap_off_header_detected() {
        assert!(tap_off_header(
            "the keyboard tap is not running (see /tmp/tessel.log): shortcuts are off\n    0  alt-h  focus west\n"
        ));
        assert!(!tap_off_header("42 key presses seen\n    3  alt-h  focus west\n"));
        assert!(!tap_off_header("no bindings loaded\n"));
    }

    #[test]
    fn truncate_utf8_safe() {
        let s = format!("{}——tail", "a".repeat(38));
        assert!(s.len() > 40);
        let t = truncate_action(&s, 40);
        assert_eq!(t.chars().count(), 40);
        assert!(t.ends_with('…'));
    }
}

# tessel

**Hyprland-style tiling for macOS.** tessel arranges your windows in a dwindle layout
across instant virtual workspaces, all driven from one config file with built-in
keybinds. It needs no SIP changes, no scripting addition and no skhd. Written in Rust.
Coming from Hyprland? See [tessel and Hyprland](docs/hyprland.md) for a feature-by-feature
comparison and a config translation table.

> **Status: early.** Developed and tested on macOS 27 on Apple Silicon with one
> display. Multiple displays are supported but have seen little testing. See
> [Limitations](#limitations).

## Features

- **No overlaps, no gaps.** tessel learns each window's minimum size from what the app
  actually accepts and moves the splits so every tile fits. The tiles always cover the
  screen area exactly.
- **Virtual workspaces**, like Hyprland and AeroSpace. All windows live on one macOS
  desktop; windows of hidden workspaces are parked in a screen corner. Switching is
  instant, with no desktop-slide animation. Quitting tessel brings every window back.
- **Built-in keyboard shortcuts**: no skhd needed. Shortcuts can run tessel commands or
  shell commands, resend a different key, or apply only in one app, and modes (Hyprland's
  submaps) make plain keys do something until Escape.
- **Workspace rules**: an app's new windows open on its workspace (Slack on 3, Music on
  5), taking you there or quietly.
- **Mouse**: modifier+drag moves a window, modifier+right-drag resizes it, dropping a
  tile on another swaps them. Optional focus follows mouse.
- **Menu bar**: TesselBar shows the workspaces and the current layout, and switches
  workspaces from a menu.
- **Fast and light.** Event-driven, with all Accessibility calls on per-app worker
  threads, so a hung app never stalls the rest. On an M3: about 100 ms to tile a new
  window, under 1 ms to act on a key press, about 0.3% CPU and 33 MB of memory when idle.
- **Self-healing.** A window frame that didn't land is re-sent, and an app that keeps
  moving its window back is left alone instead of being fought forever.

## Install

### With Homebrew

```sh
brew install bumblebottom/tap/tessel
tessel setup
```

Homebrew compiles tessel on your Mac (a minute or so, with Rust installed as a build
dependency), or downloads a ready-made build when there is one for your macOS.

`tessel setup` puts the launcher app in `/Applications/Tessel.app`, writes
`~/.config/tessel/tesselrc` if you don't have one, and starts tessel at login
(`tessel setup --dry-run` shows what it would do). After `brew upgrade tessel`, run
`tessel setup` again to restart the new version; your Accessibility permission carries
over. `tessel uninstall` undoes the setup (your config is kept).

Optional: for a coloured border around windows, add
[JankyBorders](https://github.com/FelixKratz/JankyBorders) (settings:
`~/.config/borders/bordersrc`):

```sh
brew install felixkratz/formulae/borders
brew services start borders
```

### From source

You need Xcode's command-line tools (`xcode-select --install`) and Rust
([rustup.rs](https://rustup.rs)).

```sh
git clone https://github.com/bumblebottom/Tessel-tiling.git tessel
cd tessel
./install.sh
```

This builds tessel into `~/.local/bin/tessel`, installs a small launcher app at
`/Applications/Tessel.app`, writes `~/.config/tessel/tesselrc` from
`config/tesselrc.example` if you don't have one, and starts tessel as a login agent.

Either way, allow **Tessel** in System Settings › Privacy & Security › **Accessibility** (and
**Input Monitoring** if macOS asks; if you grant Input Monitoring after tessel has
already started, run `tessel reload` to activate shortcuts). tessel starts by itself a
few seconds later. Put `~/.local/bin` on your `PATH` to use the `tessel` command.

**Coming from yabai or skhd?** Run `./cutover.sh` after installing. It stops yabai and
skhd and keeps them from starting at login; your configs are left alone.
`./rollback.sh` undoes it.

Finally, move all your windows onto one macOS desktop (Mission Control): tessel's
workspaces replace macOS desktops.

**Take the tour:** `tessel tour` walks you through every feature in about five minutes.
It shows your own shortcuts, waits until you've tried each one, and lets you skip any
step with Enter.

### Why a launcher app?

macOS grants Accessibility to an app, identified by its signature. `Tessel.app` is a
tiny launcher (`launcher/launcher.c`) that holds the permission and starts
`~/.local/bin/tessel daemon`, which inherits it. Rebuilding or updating the daemon
therefore never needs a new grant. Only rebuilding the launcher itself
(`./install.sh --app`) does, unless you sign it with a stable identity:
`TESSEL_SIGN_IDENTITY="Developer ID Application: …" ./install.sh --app`.

## Usage

The default shortcuts (`config/tesselrc.example`) use the Option key (⌥):

| keys | action |
|---|---|
| Option + H/J/K/L or arrows | focus left / down / up / right |
| Shift+Option + H/J/K/L | swap with the neighbour |
| Ctrl+Option + H/J/K/L | resize (move that edge) |
| Option + N / P | focus the next / previous window of the workspace |
| Option + M, then H/J/K/L | resize mode: H/J/K/L resize until Escape or Return |
| Option + 1…9 | show workspace N (Option+Tab: the previous one) |
| Shift+Option + 1…9 | send the window to workspace N (you stay) |
| Option + F | zoom (full screen within the layout) |
| Option + T | float / tile the window |
| Option + S / R / E | toggle split direction / rotate / balance |
| Option + Space | workspace: tiling ↔ floating |
| Option + Y | workspace: tiling ↔ stacked |
| Shift+Option + Q | close the window |
| Option + Return | new Terminal window |
| Shift+Option + R | restart tessel |

Everything is also a command:

```
tessel focus|swap <west|east|north|south>      (h/j/k/l work too)
tessel focus next|prev             # cycle the workspace's windows: tiles, then floating
tessel resize <dir> [px]           # moves the edge on that side (default 40)
tessel float | zoom | split | close
tessel workspace <n|next|prev|back>
tessel send <n> [--follow]         # silent by default
tessel layout <dwindle|stack|float|toggle-float|toggle-stack>
tessel balance | rotate | mirror [x|y]
tessel show <window id>            # go to that window's workspace and focus it
tessel tour                        # interactive walk-through of every feature
tessel reload | query [--json] | workspaces | keys | perf | debug <id>
tessel bind <combo> … | unbind <combo>   # change shortcuts until the next reload
tessel mode <name|default>         # switch shortcut mode (see Keyboard shortcuts)
tessel --window <id> <cmd>         # act on a window other than the focused one
tessel rescue                      # no daemon needed: bring parked windows back on screen
```

### Layout behaviour

- A new window splits the focused tile (dwindle). A split's direction follows its box's
  shape (wide → side by side); `split` and `rotate` pin it.
- `stack` shows every window full size; `float` leaves a workspace's windows alone.
- Dialogs, sheets and windows matching `float` rules float. Windows that can't be
  resized (Calculator, About boxes) always float.
- Floating windows stay above tiles: when you click or switch to a tile that covers one,
  tessel brings the floating window back in front and the tile keeps the keyboard.
  `floats_on_top off` turns this off.
- Directional focus moves between tiles and reaches floating windows only when no tile
  lies in that direction.
- Switching to a window on a hidden workspace (Cmd+Tab, the Dock) takes you to that
  workspace after a short delay. When a window closes, you stay where you are, even if
  macOS focuses that app's window on another workspace.

## Configuration

Everything is in `~/.config/tessel/tesselrc`. Run `tessel edit` to open it in your
editor (`$VISUAL`/`$EDITOR`, or TextEdit). tessel reloads it whenever the file is saved;
any problems show as a notification, and `tessel reload` lists them. See
`config/tesselrc.example` for every setting. In short:

```
gap 10                         # between windows
padding 10 10 10 10            # screen edges: top bottom left right
split_ratio 0.5
workspaces 9                   # how many workspaces listings show
layout dwindle                 # default layout: dwindle | stack | float
tile_workspaces 1 2 3          # optional: only these workspaces tile
float app ^Calculator$         # float rules: app / title regex, "!" negates
float title (Settings|Preferences)$
workspace 3 app ^Slack$        # Slack's new windows open on 3, and you go there
workspace 5 silent app ^Music$ # ...or open there quietly: you stay where you are
mouse_modifier opt             # option+drag moves, option+right-drag resizes (off to disable)
focus_follows_mouse off
floats_on_top on               # floating windows stay above tiles
hide_corner auto               # where hidden windows park: auto | left | right
on_workspace_change <shell command>
```

### Keyboard shortcuts

```
bind opt-h focus west                     # a tessel command
bind opt-return exec open -na Terminal    # a shell command (/bin/sh -c)
bind ctrl-t app (?i)^firefox$ key cmd-t   # only in Firefox: send Cmd+T instead
```

- A combo is `[mods-]key`, with mods `opt|cmd|ctrl|shift` joined by `+`
  (`shift+opt-1`; `alt` and `option` work too). Modifiers must match exactly.
- Letters, digits and punctuation follow your keyboard layout. Named keys: `return
  space tab escape delete left right up down home end pageup pagedown f1`…`f20`, and
  punctuation names such as `minus` or `comma`.
- A bound key never reaches the app. With `app`, it applies only while that app is
  in front; otherwise the key passes through. An app's own binding wins over a
  general one.
- Holding a key repeats focus, swap and resize, never a close, a toggle, a workspace
  switch or a launch.
- Shell commands get `~/.local/bin` and Homebrew on `PATH`, and run in their own
  process group, so apps they start survive a tessel restart.
- `tessel keys` lists the bindings and how often each fired.

Modes (Hyprland's submaps) let plain keys do something for a while:

```
bind opt-m mode resize         # Option+M enters "resize"
mode resize                    # the bind lines below work only in it...
bind h resize west 40
bind l resize east 40
bind return mode default       # ...and leave it like this, or with Escape
mode default                   # back to the normal bindings
```

In a mode only its own bindings work; other keys reach the app as usual, and Escape
always leaves (unless the mode binds it). TesselBar shows the mode's name while it's on.

Workspace rules (`workspace <n> [silent] app <regex> [title <regex>]`) apply to new
windows only, using the first rule that matches. A title the app sets within a few seconds
of opening the window still counts. Windows that were already open, or that you move
yourself, are left alone.
- `tools/lockscreen.c` (installed as `~/.local/bin/lockscreen`) locks the screen, for
  a binding such as `bind shift+cmd-l exec lockscreen`.

### Menu bar

**TesselBar** (installed by `tessel setup` and `./install.sh`, started at login) puts
two items in the menu bar: the workspace numbers, with the current one bold and
underlined by a dot (click to switch), and an icon for the current workspace's layout
(tiling, stacked or floating; click to toggle). They update the moment anything changes.
Colours follow the system accent colour; to choose your own:

```sh
defaults write io.github.bumblebottom.tessel.bar current-color 7aa2f7   # hex RGB
defaults write io.github.bumblebottom.tessel.bar other-color 565f89
defaults write io.github.bumblebottom.tessel.bar show-layout -bool false  # numbers only
```

then quit TesselBar from its menu and run `open -a TesselBar`. Quitting it keeps it
closed until your next login. `./install.sh --no-bar` skips it.

To build your own: tessel posts the distributed notification
`io.github.bumblebottom.tessel.changed` whenever workspaces, layouts or the windows on
them change (not for a window's title alone), and when a shortcut mode starts or ends.
`tessel workspaces` prints a tab-separated listing (see `bar/main.swift`): `workspace`
and `window` lines, plus a `mode <name>` line while a mode is on. `tessel query --json`
gives the full state.
`contrib/swiftbar-space.sh` is a ready-made
[SwiftBar](https://github.com/swiftbar/SwiftBar) plugin (refresh it on switch via
`on_workspace_change open -g "swiftbar://refreshplugin?name=swiftbar-space"` or a
SwiftBar schedule suffix).

`contrib/animations-off.sh` turns off macOS window animations (it saves your current
values to `animations-restore.sh` first), which makes tiling feel snappier.

## Limitations

- **One macOS desktop.** Keep every window on one desktop; windows on other macOS
  desktops are managed only while that desktop is shown.
- **Tested on macOS 27, Apple Silicon, one display.** Multiple displays are handled
  (one workspace shown per display) but have seen little testing.
- **Undocumented macOS APIs.** tessel reads window information through private
  window-server (SkyLight) and Accessibility functions, and `lockscreen` uses a private
  login function. They have been stable for years, but a macOS update could break them.
  Nothing is injected into other apps, and SIP stays on.
- Shortcuts don't fire while an app has secure keyboard entry on (password fields,
  or a terminal's "Secure Keyboard Entry"), the same as any other hotkey tool.

## Troubleshooting

- Logs: `/tmp/tessel.log`. Saved state: `~/.cache/tessel/state-v2`.
- `tessel query` shows workspaces, trees and windows; `tessel debug <id>` explains one
  window.
- Slow to react? `tessel perf` times your last 40 actions: from the key press until
  each app applied the move, and how much of that was the app.
- Windows stuck off screen: `tessel rescue`.
- Permission: `open -n /Applications/Tessel.app --args permission` asks for
  Accessibility without managing any windows.
- Stop tessel: `launchctl bootout gui/$(id -u)/io.github.bumblebottom.tessel`
  (windows come back on screen). Start it again with `./install.sh`.

## Development

```
cargo test --release                                       # unit + simulated window server
FUZZ_SEEDS=5000 FUZZ_STEPS=150 cargo test --release fuzz   # random sessions, invariants checked
tests/live_sandbox.py                                      # real window server, test windows only
tests/live_apps.py [workspace] [rounds]                    # real apps on the running daemon
```

The simulator tests check, after every step, that tiles stay inside the screen area,
never overlap, leave no gaps, and that hidden windows are off screen. They cover apps
with minimum sizes, size increments, slow and dropped frame changes, and apps that move
their own windows.

The live tests need Accessibility for your terminal. `live_sandbox.py` runs a second
daemon that manages only its own test windows; stop the real daemon first. It refuses
to run while the real one is running. `live_apps.py` uses kitty, TextEdit and
Calculator on a spare workspace and switches workspaces, so run it when you're not
using the Mac.

| file | what |
|---|---|
| `src/model.rs` | pure state machine: snapshot in, effects out (workspaces, focus, commands) |
| `src/layout.rs` | dwindle tree with minimum sizes (pure) |
| `src/geom.rs` | rectangles, directions, neighbour picking |
| `src/platform.rs` | window-server snapshots, per-app Accessibility workers, effects |
| `src/sky.rs` | read-only window-server queries (SkyLight) |
| `src/ax.rs` | Accessibility wrappers, observers, slow-app tracking |
| `src/mouse.rs` | mouse event tap: modifier drags, focus follows mouse |
| `src/keys.rs` | keyboard shortcuts: `bind` parsing, key tap thread, actions |
| `src/shim.m` | AppKit run loop, workspace and screen notifications |
| `src/config.rs` | config parser |
| `src/tour.rs` | `tessel tour`, the interactive walk-through |
| `src/main.rs` | daemon wiring, IPC socket, signals, client |
| `src/sim.rs` | simulated window server for tests |

## Acknowledgements

The layout and workspace model follow [Hyprland](https://hyprland.org)'s dwindle layout;
parking hidden windows off screen is the approach of
[AeroSpace](https://github.com/nikitabobko/AeroSpace); command names borrow from
[yabai](https://github.com/koekeishiya/yabai). tessel is an independent project, not
affiliated with any of them.

## License

MIT. See [LICENSE](LICENSE).

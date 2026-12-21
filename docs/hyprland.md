# tessel and Hyprland

tessel is modelled on [Hyprland](https://hyprland.org): dwindle tiling, instant
numbered workspaces, one config file with built-in keybinds, and a command-line
interface for everything. This page compares the two feature by feature, so you know
what carries over, what works differently, and what macOS doesn't allow.

## Why they can't be identical

Hyprland is a Wayland **compositor**: it draws every window itself, so it controls
pixels, animations, borders, blur and stacking order. tessel is a regular macOS app
that moves other apps' windows through the Accessibility API. Apple's window server
still draws everything. So tessel can decide **where windows go**, but not **how they
look** or how they animate. Anything visual in Hyprland (borders, rounding, blur,
shadows, animations, opacity) has no tessel equivalent.

Three other differences follow from this:

- **A window moves when its app agrees.** Under Hyprland a window is wherever the
  compositor says. On macOS, tessel asks the app to move or resize its window; most
  apps comply in a few milliseconds, and some refuse to go below a minimum size.
  tessel learns those minimum sizes and adjusts the splits so the tiles still cover
  the screen exactly.
- **Workspaces are virtual.** macOS desktops (Spaces) can't be switched instantly or
  scripted reliably without disabling SIP. tessel keeps every window on one macOS
  desktop and parks the windows of hidden workspaces in a screen corner, the same
  approach as AeroSpace.
- **Focus is shared with macOS.** Cmd+Tab, the Dock and clicks also change focus, and
  tessel follows along (switching to the workspace of a window you Cmd+Tab to).

## At a glance

| | Hyprland | tessel |
|---|---|---|
| Platform | Linux, Wayland compositor | macOS 14+ (tested on 27), regular app |
| Needs | its own session | Accessibility permission; SIP stays on |
| Layouts | dwindle, master (more as plugins) | dwindle, stack, float |
| Workspaces | numbered, named, special (scratchpad) | numbered, virtual |
| Config | `hyprland.conf`, reloads on save | `tesselrc`, reloads on save |
| Keybinds | built in | built in |
| CLI / IPC | `hyprctl`, two sockets, JSON | `tessel`, one socket, plain text |
| Looks and animations | full control | macOS draws everything |
| Plugins | yes (`hyprpm`) | no |

## Layouts and tiling

| Feature | Hyprland | tessel |
|---|---|---|
| Dwindle layout | yes (default) | yes (default) |
| Split direction | from the box's shape; `togglesplit` | from the box's shape; `split` pins it |
| Master layout | yes | no |
| Full-size stack | no built-in layout (groups are tabbed) | `layout stack`: every window full size |
| Floating layout for a workspace | through a window rule (`float, workspace:N`) | `layout float` |
| Toggle floating | `togglefloating` | `float` |
| Floating windows above tiles | always | yes (`floats_on_top`, on by default) |
| Fullscreen / maximise | `fullscreen` (modes 0 and 1) | `zoom` (fills the layout area) |
| Pseudotiling | yes | no |
| Groups (tabbed windows) | yes | no |
| Pin a window to all workspaces | `pin` | no |
| Rotate / mirror the tree | not built in | `rotate`, `mirror [x\|y]` |
| Equalise splits | not built in | `balance` |
| Resize a split | `resizeactive` | `resize <dir> [px]` (moves that edge) |
| Gaps | `gaps_in`, `gaps_out` | `gap`, `padding` (per side) |
| App minimum sizes | apps declare them | learned from what each app accepts |

## Workspaces

| Feature | Hyprland | tessel |
|---|---|---|
| Switch | `workspace N` | `workspace N` |
| Next / previous / last used | `e+1`, `e-1`, `previous` | `next`, `prev`, `back` |
| Move window, follow it | `movetoworkspace` | `send N --follow` |
| Move window, stay | `movetoworkspacesilent` | `send N` (the default) |
| Named workspaces | yes | no (numbers only) |
| Special workspace (scratchpad) | yes | no |
| Workspace rules (layout, gaps per workspace) | yes | layout per workspace; `tile_workspaces` limits tiling to some |
| Switch animation | configurable | none: switching is instant (10 to 60 ms measured) |
| Multiple monitors | one workspace per monitor | one workspace per display (little tested) |
| Command on switch | via the event socket | `on_workspace_change` hook |
| State kept across restarts | not applicable (restarting Hyprland ends the session) | yes: windows return to their workspaces |

## Window rules

| Feature | Hyprland | tessel |
|---|---|---|
| Float by app or title | `windowrulev2 = float, class:..., title:...` | `float app <regex>`, `float title <regex>` |
| Negated rules | yes | yes (`!`) |
| Size / position / workspace / opacity rules | yes | no |
| Dialogs and fixed-size windows | float by default | always float |

## Keybinds

| Feature | Hyprland | tessel |
|---|---|---|
| Built in, no extra daemon | yes | yes |
| Run a command | `bind = MOD, KEY, dispatcher` | `bind mods-key <tessel command>` |
| Run a shell command | `exec` | `exec` |
| Repeat while held | `binde` | automatic for focus, swap and resize |
| Mouse move / resize | `bindm` | `mouse_modifier`: drag moves, right-drag resizes |
| Drop a tile on another to swap | yes | yes |
| Per-app shortcuts | no | `bind ... app <regex> ...` |
| Send a different key | `sendshortcut` | `key <combo>` |
| Submaps (modes) | yes | no |
| Release / locked binds | `bindr`, `bindl` | no |
| Change binds at runtime | `hyprctl keyword bind ...` | `tessel bind` / `tessel unbind` |
| Usage statistics | no | `tessel keys` shows how often each fired |
| Follows the keyboard layout | yes | yes (AZERTY, Dvorak, CJK input methods) |

## Focus

| Feature | Hyprland | tessel |
|---|---|---|
| Directional focus | `movefocus` | `focus <dir>` (also h/j/k/l), crosses displays |
| Swap with neighbour | `swapwindow` | `swap <dir>` |
| Focus follows mouse | `follow_mouse` (several modes) | `focus_follows_mouse on` (focus without raising) |
| Cycle windows | `cyclenext` | no (Cmd+Tab still works) |
| Jump to a window anywhere | `focuswindow` | `show <window id>` |

## Config, CLI and scripting

| Feature | Hyprland | tessel |
|---|---|---|
| One plain-text config | yes | yes |
| Reload on save | yes | yes, errors shown as a notification |
| Open the config | — | `tessel edit` |
| Variables, `source =` includes | yes | no |
| Startup commands (`exec-once`) | yes | no (use login items) |
| Query state | `hyprctl clients`, `workspaces`, `-j` | `tessel query`, `tessel workspaces` (tab-separated) |
| Event stream | socket2 | a distributed notification on every change |
| Act on another window | `address:` selectors | `--window <id>` |
| First-run walkthrough | no | `tessel tour` |
| Recovery | — | `tessel rescue`; quitting brings every window back |

## Not possible on macOS (without disabling SIP)

- Borders, rounded corners, blur, shadows, dimming inactive windows, opacity rules.
- Window and workspace animations, and bezier curves.
- Trackpad gestures for switching workspaces (macOS keeps its own).
- A lock screen, idle daemon or wallpaper tool like the Hyprland ecosystem's
  (macOS has its own; tessel ships a small `lockscreen` helper to bind).
- Plugins that change rendering.

Tools like [JankyBorders](https://github.com/FelixKratz/JankyBorders) draw borders
around the focused window and work alongside tessel.

## Translating a Hyprland config

| `hyprland.conf` | `tesselrc` |
|---|---|
| `general { gaps_in = 5; gaps_out = 10 }` | `gap 10` / `padding 10 10 10 10` |
| `dwindle { default_split_ratio = 1.0 }` | `split_ratio 0.5` |
| `input { follow_mouse = 1 }` | `focus_follows_mouse on` |
| `bind = SUPER, H, movefocus, l` | `bind opt-h focus west` |
| `bind = SUPER SHIFT, H, swapwindow, l` | `bind shift+opt-h swap west` |
| `binde = SUPER CTRL, L, resizeactive, 40 0` | `bind ctrl+opt-l resize east 40` |
| `bind = SUPER, 2, workspace, 2` | `bind opt-2 workspace 2` |
| `bind = SUPER SHIFT, 2, movetoworkspacesilent, 2` | `bind shift+opt-2 send 2` |
| `bind = SUPER, F, fullscreen, 1` | `bind opt-f zoom` |
| `bind = SUPER, V, togglefloating` | `bind opt-t float` |
| `bind = SUPER, J, togglesplit` | `bind opt-s split` |
| `bind = SUPER, RETURN, exec, kitty` | `bind opt-return exec open -na kitty` |
| `bindm = SUPER, mouse:272, movewindow` | `mouse_modifier opt` |
| `windowrulev2 = float, class:^(pavucontrol)$` | `float app ^Calculator$` |

On a Mac the Super key's role usually goes to Option (⌥), since Cmd is taken by app
shortcuts. Any of `opt`, `cmd`, `ctrl` and `shift` can be combined.

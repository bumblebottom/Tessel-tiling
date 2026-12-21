#!/bin/bash
# <swiftbar.title>tessel workspaces</swiftbar.title>
# <swiftbar.hideAbout>true</swiftbar.hideAbout>
# <swiftbar.hideRunInTerminal>true</swiftbar.hideRunInTerminal>
# <swiftbar.hideLastUpdated>true</swiftbar.hideLastUpdated>
# <swiftbar.hideDisablePlugin>true</swiftbar.hideDisablePlugin>
# <swiftbar.refreshOnOpen>true</swiftbar.refreshOnOpen>
#
# Menu bar icon with the current workspace number. Click it for every workspace with a
# pop-out of its windows: pick a workspace to switch to it, or a window to jump to it.
# Data comes from the tessel daemon (`tessel workspaces`); refresh on switch via
# `on_workspace_change open -g "swiftbar://refreshplugin?name=swiftbar-space"` in tesselrc.

TESSEL="$HOME/.local/bin/tessel"

# menu actions: switch workspace / jump to a window, then refresh once the switch landed
if [ "$1" = "workspace" ] || [ "$1" = "desktop" ] || [ "$1" = "show" ]; then
  "$TESSEL" "$1" "$2"
  exit 0
fi

if ! data=$("$TESSEL" workspaces 2>/dev/null); then
  echo "? | sfimage=questionmark.square"
  echo "---"
  echo "tessel is not running | color=red"
  echo "Start tessel | bash=/bin/launchctl param1=kickstart param2=gui/$(id -u)/io.github.bumblebottom.tessel terminal=false refresh=true"
  exit 0
fi

# rows: "workspace <n> <active> ..." (tessel v2) or "desktop <n> <active> ..." (v1)
current=$(awk -F'\t' '($1 == "desktop" || $1 == "workspace") && $3 == "1" { print $2 }' <<<"$data")
if [ -n "$current" ] && [ "$current" -le 50 ]; then
  echo " | sfimage=${current}.square.fill"   # SF Symbols has 0.square.fill ... 50.square.fill
else
  echo "${current:-?} | sfimage=macwindow"
fi
echo "---"

clean() { local s="${1//|/}"; s="${s//$'\r'/}"; s="${s//$'\xc2\xa0'/ }"; [ ${#s} -gt 70 ] && s="${s:0:67}..."; printf '%s' "$s"; }

# Pass 1: summary line per workspace. Pass 2 (inline): its pop-out of windows.
desk="" ; apps="" ; items=()
flush() {
  [ -z "$desk" ] && return
  local label="Workspace $desk"
  [ -n "$apps" ] && label="$label — $(clean "$apps")" || label="$label — empty"
  if [ "$desk" = "$current" ]; then
    echo "$label | checked=true"
  else
    echo "$label"
  fi
  echo "--Go to Workspace $desk | bash='$0' param1=workspace param2=$desk terminal=false sfimage=arrow.right.square"
  echo "-----"
  if [ ${#items[@]} -eq 0 ]; then
    echo "--No windows | color=gray"
  else
    printf '%s\n' "${items[@]}"
  fi
}

while IFS=$'\t' read -r kind a b c; do
  case "$kind" in
    desktop|workspace)
      flush
      desk="$a"; apps=""; items=()
      ;;
    window)
      app=$(clean "$b"); title=$(clean "$c")
      case ", $apps, " in *", $app, "*) ;; *) apps="${apps:+$apps, }$app" ;; esac
      text="$app"
      [ -n "$title" ] && [ "$title" != "$app" ] && text="$app — $title"
      items+=("--$(clean "$text") | bash='$0' param1=show param2=$a terminal=false")
      ;;
  esac
done <<<"$data"
flush

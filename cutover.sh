#!/bin/sh
# Coming from yabai and/or skhd: stop them (and keep them from starting at login), then
# start tessel. tessel has its own keyboard shortcuts (`bind` in tesselrc), so skhd is not
# needed. Your yabai and skhd configs are left untouched; ./rollback.sh undoes this.
set -e
cd "$(dirname "$0")"
U=$(id -u)
LABEL=io.github.bumblebottom.tessel
[ -x ~/.local/bin/tessel ] && [ -f ~/Library/LaunchAgents/$LABEL.plist ] \
  || { echo "run ./install.sh first"; exit 1; }

for svc in com.asmvik.yabai com.koekeishiya.yabai com.koekeishiya.skhd; do
  if launchctl print gui/$U/$svc >/dev/null 2>&1 || [ -f ~/Library/LaunchAgents/$svc.plist ]; then
    launchctl bootout gui/$U/$svc 2>/dev/null || true
    launchctl disable gui/$U/$svc
    echo "stopped $svc"
  fi
done

launchctl enable gui/$U/$LABEL
launchctl bootout gui/$U/$LABEL 2>/dev/null || true
for _ in 1 2 3 4 5 6 7 8 9 10; do
  launchctl bootstrap gui/$U ~/Library/LaunchAgents/$LABEL.plist 2>/dev/null && break
  sleep 0.5
done
for _ in 1 2 3 4 5 6; do
  sleep 0.5
  ~/.local/bin/tessel query >/dev/null 2>&1 && break
done
if ~/.local/bin/tessel query >/dev/null 2>&1; then
  echo "tessel is running"
else
  echo "tessel is not answering yet: allow Tessel in System Settings > Privacy & Security >"
  echo "Accessibility (it starts by itself once allowed), and see /tmp/tessel.log"
fi
echo "tessel's workspaces are virtual: keep every window on one macOS desktop (Mission Control)."

#!/bin/sh
# Undo ./cutover.sh: stop tessel (every window parked on a hidden workspace comes back
# on screen) and start yabai / skhd again if they are installed.
cd "$(dirname "$0")"
U=$(id -u)
LABEL=io.github.bumblebottom.tessel
launchctl bootout gui/$U/$LABEL 2>/dev/null
launchctl disable gui/$U/$LABEL   # stays stopped after a reboot too
sleep 0.5
# anything still parked in a corner (needs Accessibility for this terminal)
~/.local/bin/tessel rescue 2>/dev/null

for svc in com.asmvik.yabai com.koekeishiya.yabai com.koekeishiya.skhd; do
  if [ -f ~/Library/LaunchAgents/$svc.plist ]; then
    launchctl enable gui/$U/$svc
    launchctl bootstrap gui/$U ~/Library/LaunchAgents/$svc.plist 2>/dev/null
    echo "started $svc"
  fi
done
echo "tessel stopped"

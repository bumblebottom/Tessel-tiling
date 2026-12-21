#!/bin/sh
# Build tessel, install it, and (re)start it as a login agent.
#   ./install.sh                 build the daemon into ~/.local/bin/tessel and restart it
#   ./install.sh --app           also rebuild and re-sign /Applications/Tessel.app
#   ./install.sh --no-restart    install without restarting
#
# /Applications/Tessel.app is a tiny launcher that holds the Accessibility permission and
# starts ~/.local/bin/tessel. Rebuilding the daemon never needs a new grant. Rebuilding
# the launcher with an ad-hoc signature does; to avoid that, sign it with a stable
# identity: TESSEL_SIGN_IDENTITY="Developer ID Application: ..." ./install.sh --app
set -e
cd "$(dirname "$0")"
LABEL=io.github.bumblebottom.tessel
REBUILD_APP=0
RESTART=1
for arg in "$@"; do
  case "$arg" in
    --app) REBUILD_APP=1 ;;
    --no-restart) RESTART=0 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

cargo build --release
mkdir -p ~/.local/bin
cp target/release/tessel ~/.local/bin/tessel.new
mv ~/.local/bin/tessel.new ~/.local/bin/tessel      # fresh inode: macOS caches signatures per file
clang -O2 -o ~/.local/bin/lockscreen.new tools/lockscreen.c
mv ~/.local/bin/lockscreen.new ~/.local/bin/lockscreen

APP=/Applications/Tessel.app
if [ "$REBUILD_APP" = 1 ] || [ ! -x "$APP/Contents/MacOS/tessel" ]; then
  clang -O2 -framework ApplicationServices -o launcher/tessel-launcher launcher/launcher.c
  mkdir -p "$APP/Contents/MacOS"
  cp Info.plist "$APP/Contents/Info.plist"
  rm -f "$APP/Contents/MacOS/tessel"
  cp launcher/tessel-launcher "$APP/Contents/MacOS/tessel"
  if [ -n "$TESSEL_SIGN_IDENTITY" ]; then
    codesign -f -s "$TESSEL_SIGN_IDENTITY" -i "$LABEL" "$APP"
    echo "launcher signed with $TESSEL_SIGN_IDENTITY"
  else
    codesign -f -s - -i "$LABEL" "$APP"
    echo "launcher signed ad hoc: allow Tessel in System Settings > Privacy & Security > Accessibility"
  fi
fi

mkdir -p ~/.config/tessel
if [ ! -f ~/.config/tessel/tesselrc ]; then
  cp config/tesselrc.example ~/.config/tessel/tesselrc
  echo "wrote ~/.config/tessel/tesselrc (from config/tesselrc.example)"
fi

PLIST=~/Library/LaunchAgents/$LABEL.plist
mkdir -p ~/Library/LaunchAgents
cp $LABEL.plist "$PLIST"
if [ "$RESTART" = 1 ]; then
  U=$(id -u)
  launchctl enable gui/$U/$LABEL 2>/dev/null || true
  launchctl bootout gui/$U/$LABEL 2>/dev/null || true
  # bootout returns before the job is fully gone: retry the bootstrap briefly
  started=0
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    if launchctl bootstrap gui/$U "$PLIST" 2>/dev/null; then
      started=1
      break
    fi
    sleep 0.5
  done
  if [ "$started" = 0 ]; then
    echo "warning: could not start launch agent $LABEL (try: launchctl bootstrap gui/$U $PLIST)" >&2
  fi
fi
echo "installed. Logs: /tmp/tessel.log"
echo "New to tessel? Once it's allowed in Accessibility, run: tessel tour"

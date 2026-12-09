#!/bin/bash
# Installs the helpers YTM Lite needs (mpv = audio engine, yt-dlp = stream resolver, deno = JS runtime for yt-dlp)
# and optionally starts the app at login.   Usage: ./setup-mac.sh [--autostart] [path/to/"YTM Lite.app"]
set -euo pipefail
AUTOSTART=0; APP="/Applications/YTM Lite.app"
for a in "$@"; do case "$a" in --autostart) AUTOSTART=1;; *) APP="$a";; esac; done

if ! command -v brew >/dev/null 2>&1 && [ ! -x /opt/homebrew/bin/brew ]; then
  echo "Homebrew is required: https://brew.sh  (install it, then re-run this script)"; exit 1
fi
eval "$(/opt/homebrew/bin/brew shellenv 2>/dev/null || brew shellenv)"
brew install mpv yt-dlp deno

if [ -d "$APP" ]; then xattr -dr com.apple.quarantine "$APP" 2>/dev/null || true; fi

if [ "$AUTOSTART" = 1 ]; then
  PL="$HOME/Library/LaunchAgents/com.ytmlite.agent.plist"; mkdir -p "$(dirname "$PL")"
  cat > "$PL" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>com.ytmlite.agent</string>
  <key>ProgramArguments</key><array><string>$APP/Contents/MacOS/ytm-lite</string><string>--background</string></array>
  <key>RunAtLoad</key><true/>
</dict></plist>
PLIST
  launchctl unload "$PL" 2>/dev/null || true; launchctl load "$PL"
  echo "Autostart enabled."
fi
echo "Done. Open YTM Lite (menu-bar icon, top right)."

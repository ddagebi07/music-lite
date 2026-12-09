# YTM Lite for Mac (Apple Silicon)

Native macOS app (menu-bar item + native window, no browser/WebView). Same engine as the Windows version: `mpv` plays audio,
`yt-dlp` resolves YouTube Music streams, and your **phone** controls it through a small built-in web page. Features (search, playlists,
YouTube login/library, phone remote with lock-screen controls) are described in README.md.

## Build & install
```bash
./build-mac.sh                       # needs Rust; produces dist-mac/YTM-Lite-mac-arm64.zip
cp -R "dist-mac/YTM Lite.app" /Applications/
./setup-mac.sh --autostart           # brew install mpv yt-dlp deno (+ start at login)
open "/Applications/YTM Lite.app"
```
(If you downloaded a pre-built zip instead: `xattr -dr com.apple.quarantine "YTM Lite.app"` — setup-mac.sh does this for you.)

## Use
Click the menu-bar icon: **Open player** (the native window), **Pair phone (QR code)**, Play/Pause, Next, Previous,
Update yt-dlp, Open log (`~/Library/Application Support/YTMLite/log.txt`), Quit. Closing the window keeps the music playing.
Sign in from the window's **Account** tab (Safari/Firefox/Chrome/Edge cookies, or paste cookies.txt). Safari needs
Full Disk Access for Terminal/the app the first time.
Keyboard media keys are handled by mpv and forwarded to the player; if they do nothing, macOS may need to let the
app control media keys under System Settings → Privacy & Security.
macOS asks once whether the app may accept incoming connections / use the local network: choose **Allow** (the phone remote needs it).

## Same stability / low-resource design as Windows
Supervised mpv with auto-restart and resume, watchdog, single-instance lock, stale-mpv cleanup after a crash,
weekly yt-dlp auto-update, token-protected LAN API. Menu bar uses an idle-sleeping event loop (no polling).

If YouTube says "Sign in to confirm you're not a bot": set `"cookies_browser": "firefox"` (or `"safari"`/`"chrome"`) in
`~/Library/Application Support/YTMLite/config.json` and restart.

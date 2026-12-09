# YTM Lite (Windows)

A small native YouTube Music player. Audio is played by `mpv` (audio only), the window is a **native Windows UI**
(no browser, no Electron/WebView), and your phone can control everything over Wi-Fi.

## Install
1. Unzip, keep `ytm-lite.exe` and `setup.ps1` together, then run
   `powershell -ExecutionPolicy Bypass -File setup.ps1 -Autostart`
   (downloads `mpv.exe`, `yt-dlp.exe`, `deno.exe` beside the exe; `-Autostart` starts it hidden at login).
2. Run `ytm-lite.exe`. The window opens and a tray icon appears. Closing the window keeps the music playing;
   left-click the tray icon to reopen it, right-click for the menu.

## Features
- **Search** YouTube Music, play, queue. Paste a playlist link into the search box to open it.
- **Playlists**: create local playlists, add any song (“+ List”), rename/delete/reorder by editing, play or shuffle,
  save the queue as a playlist, open any YouTube / YouTube Music playlist by link and save it.
- **Account (login)**: import your YouTube login from Firefox/Edge/Chrome on this PC, or paste a `cookies.txt`.
  Then your **YouTube Music library and Liked songs** appear in the Playlists tab, and "confirm you're not a bot" errors go away.
  Cookies stay on this PC (`%APPDATA%\YTMLite\cookies.txt`), are never shown to the phone, and no network API can change them.
- **Phone tab**: scan the QR code. The phone gets search, queue, playlists, library, seek, volume, plus
  **lock-screen controls** (🔒 button) and can be added to the home screen. Media keys work on the PC.

## Why it is light and stable
- Window = native Slint UI with a *software* renderer: no GPU/OpenGL requirement, nothing running while the window is closed.
- ~18 MB RAM with the window closed, ~21 MB open, ~0 % CPU while playing (measured on the Linux build; mpv itself is extra).
- Supervised `mpv` (auto-restart + resume), watchdog, job object (no orphaned mpv), weekly yt-dlp auto-update and on repeated failures,
  atomic config writes, size-capped log (`%APPDATA%\YTMLite\log.txt`).

## Security notes
Remote API needs a random 128-bit token (in the QR link); traffic is plain HTTP on your LAN, so only use trusted networks and never
port-forward it. Host-header check blocks DNS-rebinding; track IDs are validated before reaching mpv. "Reset pairing" (Phone tab)
invalidates all phones.

## Limits
- Unofficial: relies on yt-dlp and YouTube Music's web API, which can change. Personal use only; mind YouTube's ToS.
- Chrome/Edge usually lock their cookie store while running (and newer versions encrypt it so yt-dlp cannot read it):
  use Firefox, or paste a cookies.txt exported by a browser extension.
- The phone page's home-screen icon is an SVG: Android shows it, iOS uses a generic icon.
- Third-party license: the UI toolkit Slint is GPL-3.0 / royalty-free-license / commercial. Fine for personal use;
  if you redistribute binaries, comply with its license (https://slint.dev).

## Keyboard shortcuts and tray (Windows)

Global shortcuts work everywhere, also while the window is closed. Defaults: Ctrl+Alt+Space play/pause,
Ctrl+Alt+Left/Right previous/next, Ctrl+Alt+Up/Down volume, Ctrl+Alt+End mute, Ctrl+Alt+M show/hide the window.
Change them on the **Keys** tab (any of Ctrl/Alt/Shift/Win plus a key, e.g. `Win+ScrollLock`, `Win+Pause`, `Shift+F9`;
empty = off). The tab shows whether Windows accepted each one. Some combinations are reserved by Windows itself
(for example Win+PrtSc takes screenshots) and will show "in use by another program". Keyboard media keys always work.

Tray icon: left click opens a compact player flyout above the taskbar (title, seek, prev/play/next, volume, "Open player"; it closes when you click elsewhere), double click opens the full window, middle click plays/pauses, right click shows the menu (now playing, play/pause,
next/previous, volume, mute, open, shortcuts, phone pairing). The tooltip shows the current song.

## Phone connection stays the same

The pairing code and port (8765) are stored in `config.json` and never change unless you press "Reset pairing". The port is
never shifted: if it is busy the app waits and retries. The Phone tab also shows an address by PC name that survives IP
changes. The phone page keeps retrying when the PC sleeps or the Wi-Fi drops. For the best result give the PC a fixed
IP/DHCP reservation in your router and run `setup.ps1 -Autostart` (as administrator once, to open the firewall).

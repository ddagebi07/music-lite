//! Windows tray icon, global media keys, single-instance guard.
use crate::{ui, util::lock, App};
use crate::hotkeys;
use std::sync::atomic::{AtomicI64, AtomicIsize, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static APP: OnceLock<Arc<App>> = OnceLock::new();
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
const WM_TRAY: u32 = WM_APP + 1;
const ID_OPEN: usize = 1;
const ID_PAIR: usize = 2;
const ID_PLAY: usize = 3;
const ID_NEXT: usize = 4;
const ID_PREV: usize = 5;
const ID_RESET: usize = 6;
const ID_UPDATE: usize = 7;
const ID_LOG: usize = 8;
const ID_QUIT: usize = 9;
const ID_VOLUP: usize = 10;
const ID_VOLDN: usize = 11;
const ID_KEYS: usize = 12;
const ID_NOW: usize = 13;
const ID_MUTE: usize = 14;
const ID_TOGGLE: usize = 15;
const WM_RELOAD_KEYS: u32 = WM_APP + 2;
const TIMER_TIP: usize = 1;
const TIMER_FLY: usize = 2;
static FLY_OPENED_MS: AtomicI64 = AtomicI64::new(0);
static FLY_WAS_FG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const HK_BASE: i32 = 10; // hotkey ids 10.. = hotkeys::ACTIONS, 1..3 = media keys
static HWND_ATOM: AtomicIsize = AtomicIsize::new(0);
static PREMUTE: AtomicI64 = AtomicI64::new(50);

fn action_id(action: &str) -> usize {
    match action {
        "play_pause" => ID_PLAY,
        "next" => ID_NEXT,
        "prev" => ID_PREV,
        "vol_up" => ID_VOLUP,
        "vol_down" => ID_VOLDN,
        "mute" => ID_MUTE,
        "show" => ID_TOGGLE,
        _ => 0,
    }
}

fn fly_hwnd() -> HWND {
    unsafe { FindWindowW(std::ptr::null(), w("YTM Lite Flyout").as_ptr()) }
}

/// Usable screen area (excludes the taskbar): (left, top, right, bottom) in pixels.
pub fn work_area() -> (i32, i32, i32, i32) {
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut RECT as *mut _, 0) == 0 {
            return (0, 0, 1280, 720);
        }
        (r.left, r.top, r.right, r.bottom)
    }
}

/// Called (UI thread) right after the flyout was shown: keep it out of the taskbar / Alt+Tab and start focus tracking.
pub fn flyout_opened() {
    FLY_OPENED_MS.store(crate::util::now_ms() as i64, SeqCst);
    FLY_WAS_FG.store(false, SeqCst);
    unsafe {
        let h = fly_hwnd();
        if !h.is_null() {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            SetWindowLongPtrW(h, GWL_EXSTYLE, (ex | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize));
            SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
            SetForegroundWindow(h);
        }
    }
}

/// Close the flyout when the user clicks anywhere else (it lost the foreground).
fn watch_flyout() {
    if !ui::flyout_visible() {
        return;
    }
    let age = crate::util::now_ms() as i64 - FLY_OPENED_MS.load(SeqCst);
    let fg = unsafe { GetForegroundWindow() };
    let mine = fly_hwnd();
    let is_fg = !mine.is_null() && fg == mine;
    if is_fg {
        FLY_WAS_FG.store(true, SeqCst);
    } else if age > 400 && (FLY_WAS_FG.load(SeqCst) || age > 2500) {
        ui::flyout_hide();
    }
}

/// Ask the tray thread to re-read the configured shortcuts and register them again.
pub fn reload_hotkeys() {
    let h = HWND_ATOM.load(SeqCst);
    if h != 0 {
        unsafe {
            PostMessageW(h as HWND, WM_RELOAD_KEYS, 0, 0);
        }
    }
}

/// Runs on the tray thread (the window's owner). Registers media keys and every configured shortcut.
fn register_hotkeys(hwnd: HWND) {
    let Some(app) = APP.get() else { return };
    unsafe {
        for id in 1..(HK_BASE + 32) {
            UnregisterHotKey(hwnd, id);
        }
        RegisterHotKey(hwnd, 1, 0, VK_MEDIA_PLAY_PAUSE as u32);
        RegisterHotKey(hwnd, 2, 0, VK_MEDIA_NEXT_TRACK as u32);
        RegisterHotKey(hwnd, 3, 0, VK_MEDIA_PREV_TRACK as u32);
        for (i, (action, label, _)) in hotkeys::ACTIONS.iter().enumerate() {
            let text = crate::util::lock(&app.cfg).hotkey(action);
            let st = match hotkeys::parse(&text) {
                Ok(None) => "disabled".to_string(),
                Ok(Some(c)) => {
                    // MOD_NOREPEAT (0x4000): holding the keys must not skip a dozen tracks
                    if RegisterHotKey(hwnd, HK_BASE + i as i32, c.mods | 0x4000, c.vk) != 0 {
                        "active".to_string()
                    } else {
                        crate::util::log(format!("hotkey {text} ({label}) is taken by another program or Windows"));
                        "in use by another program".to_string()
                    }
                }
                Err(e) => e,
            };
            hotkeys::set_status(action, &st);
        }
    }
}

fn set_tip(hwnd: HWND) {
    let Some(app) = APP.get() else { return };
    let (np, playing) = app.player.now_playing();
    let tip = match np {
        Some(t) => format!("{}{}", if playing { "" } else { "Paused: " }, t),
        None => "YTM Lite".to_string(),
    };
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_TIP;
        for (i, c) in tip.encode_utf16().take(120).enumerate() {
            nid.szTip[i] = c;
        }
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn add_icon(hwnd: HWND) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        for (i, c) in "YTM Lite".encode_utf16().enumerate() {
            nid.szTip[i] = c;
        }
        Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_icon(hwnd: HWND) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn show_menu(hwnd: HWND) {
    let Some(app) = APP.get() else { return };
    let (np, playing) = app.player.now_playing();
    let key = |a: &str| {
        let k = crate::util::lock(&app.cfg).hotkey(a);
        if k.is_empty() { String::new() } else { format!("\t{k}") }
    };
    unsafe {
        let menu = CreatePopupMenu();
        let head = np.map(|t| t.chars().take(60).collect::<String>()).unwrap_or_else(|| "Nothing playing".into());
        AppendMenuW(menu, MF_STRING | MF_GRAYED, ID_NOW, w(&head).as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let items: Vec<(usize, String)> = vec![
            (ID_PLAY, format!("{}{}", if playing { "Pause" } else { "Play" }, key("play_pause"))),
            (ID_NEXT, format!("Next{}", key("next"))),
            (ID_PREV, format!("Previous{}", key("prev"))),
            (ID_VOLUP, format!("Volume up{}", key("vol_up"))),
            (ID_VOLDN, format!("Volume down{}", key("vol_down"))),
            (ID_MUTE, format!("Mute{}", key("mute"))),
        ];
        for (id, label) in items {
            AppendMenuW(menu, MF_STRING, id, w(&label).as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let more: [(usize, String); 5] = [
            (ID_OPEN, format!("Open player{}", key("show"))),
            (ID_KEYS, "Keyboard shortcuts...".into()),
            (ID_PAIR, "Pair phone (QR code)".into()),
            (ID_UPDATE, "Update yt-dlp now".into()),
            (ID_LOG, "Open log".into()),
        ];
        for (id, label) in more {
            AppendMenuW(menu, MF_STRING, id, w(&label).as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, ID_QUIT, w("Quit").as_ptr());
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd); // required so the menu closes when clicking elsewhere
        TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
    }
}

fn do_command(hwnd: HWND, id: usize) {
    let Some(app) = APP.get() else { return };
    // never block the UI thread on player/network calls
    let spawn = |f: Box<dyn FnOnce() + Send>| {
        std::thread::spawn(f);
    };
    match id {
        ID_OPEN => ui::show(None),
        ID_PAIR => ui::show(Some(4)),
        ID_KEYS => ui::show(Some(5)),
        ID_TOGGLE => ui::toggle(),
        ID_VOLUP | ID_VOLDN => {
            let a = app.clone();
            let up = id == ID_VOLUP;
            spawn(Box::new(move || {
                let v = a.player.volume();
                a.player.set_volume(if up { v + 5 } else { v - 5 });
            }));
        }
        ID_MUTE => {
            let a = app.clone();
            spawn(Box::new(move || {
                let v = a.player.volume();
                if v > 0 {
                    PREMUTE.store(v, SeqCst);
                    a.player.set_volume(0);
                } else {
                    a.player.set_volume(PREMUTE.load(SeqCst).max(20));
                }
            }));
        }
        ID_PLAY => {
            let a = app.clone();
            spawn(Box::new(move || a.player.toggle()));
        }
        ID_NEXT => {
            let a = app.clone();
            spawn(Box::new(move || a.player.next()));
        }
        ID_PREV => {
            let a = app.clone();
            spawn(Box::new(move || a.player.prev()));
        }
        ID_RESET => {
            let mut c = lock(&app.cfg);
            c.token = crate::util::new_token();
            c.save();
        }
        ID_UPDATE => {
            let a = app.clone();
            spawn(Box::new(move || crate::update_ytdlp(&a)));
        }
        ID_LOG => crate::util::open_file(&crate::util::config_dir().join("log.txt")),
        ID_QUIT => {
            ui::quit();
            unsafe {
                DestroyWindow(hwnd);
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            match (lp as u32) & 0xFFFF {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                WM_LBUTTONUP => ui::flyout(), // compact player above the taskbar
                WM_LBUTTONDBLCLK => {
                    ui::flyout_hide();
                    do_command(hwnd, ID_OPEN) // double click = full window
                }
                WM_MBUTTONUP => do_command(hwnd, ID_PLAY), // middle click = play / pause
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            do_command(hwnd, wp & 0xFFFF);
            0
        }
        WM_HOTKEY => {
            let id = match wp as i32 {
                1 => ID_PLAY,
                2 => ID_NEXT,
                3 => ID_PREV,
                n if n >= HK_BASE => hotkeys::ACTIONS.get((n - HK_BASE) as usize).map(|a| action_id(a.0)).unwrap_or(0),
                _ => 0,
            };
            do_command(hwnd, id);
            0
        }
        WM_RELOAD_KEYS => {
            register_hotkeys(hwnd);
            0
        }
        WM_TIMER => {
            if wp == TIMER_TIP {
                set_tip(hwnd);
            } else if wp == TIMER_FLY {
                watch_flyout();
            }
            0
        }
        WM_DESTROY => {
            remove_icon(hwnd);
            PostQuitMessage(0);
            0
        }
        m if Some(&m) == TASKBAR_CREATED.get() => {
            add_icon(hwnd); // Explorer restarted: put the icon back
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn spawn(app: Arc<App>) {
    let _ = APP.set(app);
    std::thread::Builder::new().name("tray".into()).spawn(|| unsafe {
        let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(w("TaskbarCreated").as_ptr()));
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = w("YTMLiteHidden");
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(0, class.as_ptr(), w("YTM Lite").as_ptr(), 0, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
        if hwnd.is_null() {
            crate::util::log("tray window creation failed");
            return;
        }
        add_icon(hwnd);
        HWND_ATOM.store(hwnd as isize, SeqCst);
        register_hotkeys(hwnd);
        SetTimer(hwnd, TIMER_FLY, 150, None);
        SetTimer(hwnd, TIMER_TIP, 2000, None); // tooltip shows what is playing
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }).ok();
}

//! Windows tray icon, global media keys, single-instance guard.
use crate::{ui, util::lock, App};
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
    unsafe {
        let menu = CreatePopupMenu();
        let items: [(usize, &str); 8] = [
            (ID_OPEN, "Open player"),
            (ID_PAIR, "Pair phone (QR code)"),
            (ID_PLAY, "Play / Pause"),
            (ID_NEXT, "Next"),
            (ID_PREV, "Previous"),
            (ID_RESET, "Reset phone pairing"),
            (ID_UPDATE, "Update yt-dlp now"),
            (ID_LOG, "Open log"),
        ];
        for (id, label) in items {
            AppendMenuW(menu, MF_STRING, id, w(label).as_ptr());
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
                WM_LBUTTONUP => do_command(hwnd, ID_OPEN),
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            do_command(hwnd, wp & 0xFFFF);
            0
        }
        WM_HOTKEY => {
            let id = match wp {
                1 => ID_PLAY,
                2 => ID_NEXT,
                3 => ID_PREV,
                _ => 0,
            };
            do_command(hwnd, id);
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
        RegisterHotKey(hwnd, 1, 0, VK_MEDIA_PLAY_PAUSE as u32);
        RegisterHotKey(hwnd, 2, 0, VK_MEDIA_NEXT_TRACK as u32);
        RegisterHotKey(hwnd, 3, 0, VK_MEDIA_PREV_TRACK as u32);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }).ok();
}

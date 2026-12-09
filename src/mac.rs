//! macOS menu-bar item (tray-icon). The window itself is the Slint window in ui.rs.
use crate::{server::App, ui, util};
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};

/// 44x44 template icon (black + alpha; macOS tints it for light/dark menu bars): ring with a play triangle.
fn icon() -> Icon {
    const N: i32 = 44;
    let mut px = vec![0u8; (N * N * 4) as usize];
    let tri = [(17.0f32, 13.0f32), (17.0, 31.0), (32.0, 22.0)];
    let side = |a: (f32, f32), b: (f32, f32), p: (f32, f32)| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
    for y in 0..N {
        for x in 0..N {
            let p = (x as f32 + 0.5, y as f32 + 0.5);
            let d = ((p.0 - 22.0).powi(2) + (p.1 - 22.0).powi(2)).sqrt();
            let ring = (18.0..=21.0).contains(&d);
            let (s1, s2, s3) = (side(tri[0], tri[1], p), side(tri[1], tri[2], p), side(tri[2], tri[0], p));
            let inside = (s1 >= 0.0 && s2 >= 0.0 && s3 >= 0.0) || (s1 <= 0.0 && s2 <= 0.0 && s3 <= 0.0);
            if ring || inside {
                px[((y * N + x) * 4 + 3) as usize] = 255;
            }
        }
    }
    Icon::from_rgba(px, N as u32, N as u32).expect("icon")
}

/// Call on the main thread after the event loop has started.
pub fn install_tray(app: Arc<App>) {
    let menu = Menu::new();
    let it = |t: &str| MenuItem::new(t, true, None);
    let (open, pair, play, next, prev) = (it("Open player"), it("Pair phone (QR code)"), it("Play / Pause"), it("Next"), it("Previous"));
    let (update, log, quit) = (it("Update yt-dlp now"), it("Open log"), it("Quit"));
    let _ = menu.append_items(&[
        &open, &pair, &PredefinedMenuItem::separator(), &play, &next, &prev,
        &PredefinedMenuItem::separator(), &update, &log, &PredefinedMenuItem::separator(), &quit,
    ]);
    let ids: Vec<MenuId> = [&open, &pair, &play, &next, &prev, &update, &log, &quit].iter().map(|i| i.id().clone()).collect();

    // The handler runs on the main thread: keep it instant, push real work to threads.
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
        let Some(n) = ids.iter().position(|i| *i == e.id) else { return };
        let a = app.clone();
        match n {
            0 => ui::show(None),
            1 => ui::show(Some(4)),
            2 => { std::thread::spawn(move || a.player.toggle()); }
            3 => { std::thread::spawn(move || a.player.next()); }
            4 => { std::thread::spawn(move || a.player.prev()); }
            5 => { std::thread::spawn(move || crate::update_ytdlp(&a)); }
            6 => util::open_file(&util::config_dir().join("log.txt")),
            _ => ui::quit(),
        }
    })));

    match TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip("YTM Lite").with_icon_templated(icon()).build() {
        Ok(t) => std::mem::forget(t), // lives for the whole process
        Err(e) => util::log(format!("tray failed: {e}")),
    }
}

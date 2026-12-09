#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod auth;
mod config;
mod hotkeys;
#[cfg(target_os = "macos")]
mod mac;
mod ops;
mod player;
mod resolver;
mod server;
mod store;
#[cfg(windows)]
mod tray;
mod ui;
mod util;
mod ytm;
#[cfg(windows)]
mod winutil;

use server::App;
use std::{process::Command, sync::{atomic::{AtomicU16, Ordering::SeqCst}, Arc, Mutex}, time::Duration};
use util::{find_bin, lock, log, now_secs, run_capture};

const WEEK: u64 = 7 * 24 * 3600;

/// YouTube changes break yt-dlp regularly; keeping it fresh is the main stability lever.
pub fn update_ytdlp(app: &Arc<App>) {
    let mut c = Command::new(find_bin("yt-dlp"));
    c.arg("-U");
    match run_capture(c, 180) {
        Ok(out) => log(format!("yt-dlp update: {}", out.trim().lines().last().unwrap_or(""))),
        Err(e) => log(format!("yt-dlp update failed: {e}")),
    }
    let mut cfg = lock(&app.cfg);
    cfg.last_ytdlp_check = now_secs();
    cfg.save();
}

fn updater(app: Arc<App>) {
    let mut last_trouble = 0u64;
    std::thread::sleep(Duration::from_secs(30)); // never compete with startup
    loop {
        let due = now_secs().saturating_sub(lock(&app.cfg).last_ytdlp_check) > WEEK;
        let trouble = app.player.trouble.swap(false, SeqCst) && now_secs() - last_trouble > 6 * 3600;
        if due || trouble {
            if trouble {
                last_trouble = now_secs();
            }
            update_ytdlp(&app);
        }
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn main() {
    std::panic::set_hook(Box::new(|i| log(format!("panic: {i}"))));
    let background = std::env::args().any(|a| a == "--background");

    if !util::single_instance() {
        util::poke_running_instance(); // asks the running instance to show its window
        return;
    }
    #[cfg(unix)]
    util::kill_stale_mpv();

    let cfg = config::Config::load();
    let _ = ytm::COOKIES.set(cfg.cookies_browser.clone());
    let player = player::Player::new(cfg.volume, cfg.radio, &cfg.cookies_browser);
    auth::init();
    let app = Arc::new(App {
        cfg: Mutex::new(cfg),
        player: player.clone(),
        port: AtomicU16::new(0),
        store: store::Store::load(),
        yt_cache: Mutex::new(Vec::new()),
    });
    player.start();
    if let Err(e) = server::spawn(app.clone()) {
        log(format!("server failed: {e}"));
    }
    {
        let a = app.clone();
        std::thread::Builder::new().name("updater".into()).spawn(move || updater(a)).ok();
    }

    #[cfg(windows)]
    tray::spawn(app.clone());

    // macOS menu-bar item must be created on the main thread once the event loop is running
    let a = app.clone();
    let on_started = move || {
        #[cfg(target_os = "macos")]
        mac::install_tray(a);
        #[cfg(not(target_os = "macos"))]
        let _ = a;
    };

    if let Err(e) = ui::run(app.clone(), background, on_started) {
        log(format!("UI failed: {e}"));
        eprintln!("UI failed: {e}");
    }
    player.shutdown();
}

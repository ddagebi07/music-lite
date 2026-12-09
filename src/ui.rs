//! Native window (Slint, software renderer: no GPU/OpenGL, no browser). The window only exists while it is
//! visible; closing it hides it (music keeps playing, the tray/menu-bar item stays).
//! Rule: the UI thread never blocks. Network / mpv work runs on worker threads and reports back via the event loop.
use crate::{
    hotkeys,
    server::{self, App},
    util::{lock, log},
    ytm::{ListRef, Track},
};
use serde_json::Value;
use slint::{CloseRequestResponse, ComponentHandle, Model, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel, Weak};
use std::sync::{
    atomic::{AtomicBool, Ordering::SeqCst},
    Arc, Mutex,
};

slint::include_modules!();

static WEAK: Mutex<Option<Weak<MainWindow>>> = Mutex::new(None);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static MINI: Mutex<Option<Weak<MiniWindow>>> = Mutex::new(None);
static MINI_VISIBLE: AtomicBool = AtomicBool::new(false);
static KICK: AtomicBool = AtomicBool::new(false); // ask the poller for an immediate refresh

enum Entry {
    Local(String),
    Lib(String),
    None,
}

struct Detail {
    local: bool,
    id: String,
    title: String,
    tracks: Vec<Track>,
}

#[derive(Default)]
struct Ui {
    results: Vec<Track>,
    queue: Vec<Track>,
    qver: Option<u64>,
    idx: Option<usize>,
    entries: Vec<Entry>,
    lib: Option<Vec<ListRef>>,
    detail: Option<Detail>,
    picker: Vec<Track>,
    picker_ids: Vec<String>,
}

type St = Arc<Mutex<Ui>>;

// ---------------------------------------------------------------- small helpers

fn mmss(s: u32) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

fn row(t: &Track, cur: bool) -> Row {
    let sub = match (t.artist.is_empty(), t.dur) {
        (true, 0) => String::new(),
        (true, d) => mmss(d),
        (false, 0) => t.artist.clone(),
        (false, d) => format!("{}  ·  {}", t.artist, mmss(d)),
    };
    Row { id: t.id.clone().into(), title: t.title.clone().into(), sub: sub.into(), cur, head: false }
}

fn head(s: &str) -> Row {
    Row { id: "".into(), title: s.into(), sub: "".into(), cur: false, head: true }
}

fn rows(tracks: &[Track], cur: Option<usize>) -> ModelRc<Row> {
    ModelRc::new(VecModel::from(tracks.iter().enumerate().map(|(i, t)| row(t, Some(i) == cur)).collect::<Vec<_>>()))
}

fn say(w: &MainWindow, s: impl Into<SharedString>) {
    w.set_status(s.into());
}

fn bg(f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(f);
}

/// Run `work` on a thread, then `done` on the UI thread. Shows a busy message meanwhile.
fn job<T: Send + 'static>(w: &Weak<MainWindow>, msg: &str, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&MainWindow, T) + Send + 'static) {
    if let Some(win) = w.upgrade() {
        win.set_busy(true);
        say(&win, msg);
    }
    let w2 = w.clone();
    std::thread::spawn(move || {
        let r = work();
        let _ = w2.upgrade_in_event_loop(move |win| {
            win.set_busy(false);
            say(&win, "");
            done(&win, r);
        });
    });
}

fn qr_image(text: &str) -> Image {
    let Some((n, mods)) = server::qr_modules(text) else { return Image::default() };
    let quiet = 4usize;
    let scale = (264 / (n + 2 * quiet)).max(3);
    let size = (n + 2 * quiet) * scale;
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(size as u32, size as u32);
    let px = buf.make_mut_slice();
    for p in px.iter_mut() {
        *p = Rgba8Pixel { r: 255, g: 255, b: 255, a: 255 };
    }
    for y in 0..n {
        for x in 0..n {
            if mods[y * n + x] {
                for dy in 0..scale {
                    for dx in 0..scale {
                        px[((y + quiet) * scale + dy) * size + (x + quiet) * scale + dx] = Rgba8Pixel { r: 0, g: 0, b: 0, a: 255 };
                    }
                }
            }
        }
    }
    Image::from_rgba8(buf)
}

// ---------------------------------------------------------------- view refreshers (UI thread)

fn refresh_pairing(w: &MainWindow, app: &App) {
    let host = server::lan_ip().map(|i| i.to_string());
    match host {
        Some(h) => {
            let url = server::remote_url(app, &h);
            w.set_qr(qr_image(&url));
            w.set_pair_url(format!("{url}\n(If a scan fails, type this address into the phone's browser.)").into());
            let alt = server::host_name()
                .map(|n| {
                    let (port, t) = (app.port.load(SeqCst), lock(&app.cfg).token.clone());
                    format!("By name, valid even if this PC's IP changes: http://{n}:{port}/#t={t}  (iPhone: http://{n}.local:{port}/#t={t})")
                })
                .unwrap_or_default();
            w.set_pair_alt(alt.into());
        }
        None => {
            w.set_qr(Image::default());
            w.set_pair_url("No network connection found. Connect this PC to Wi-Fi/Ethernet, then reopen this tab.".into());
        }
    }
}

fn refresh_keys(w: &MainWindow, app: &App) {
    let rows: Vec<KeyRow> = hotkeys::ACTIONS
        .iter()
        .map(|(a, label, _)| {
            let combo = lock(&app.cfg).hotkey(a);
            let state = if cfg!(windows) { if combo.is_empty() { "disabled".to_string() } else { hotkeys::status_of(a) } } else { "Windows only".to_string() };
            KeyRow { name: (*label).into(), state: state.into() }
        })
        .collect();
    w.set_keys(ModelRc::new(VecModel::from(rows)));
}

fn load_key_edits(w: &MainWindow, app: &App) {
    let v: Vec<SharedString> = hotkeys::ACTIONS.iter().map(|(a, _, _)| lock(&app.cfg).hotkey(a).into()).collect();
    w.set_key_edit(ModelRc::new(VecModel::from(v)));
    refresh_keys(w, app);
}

fn refresh_account(w: &MainWindow, app: &App) {
    let si = app.signed_in();
    w.set_signed_in(si);
    w.set_account_text(
        if si {
            "Your login is saved. Your YouTube Music playlists and liked songs are in the Playlists tab."
        } else {
            "Signing in unlocks your library and liked songs, and helps when YouTube asks to \u{201c}confirm you're not a bot\u{201d}."
        }
        .into(),
    );
}

fn refresh_playlists(w: &MainWindow, app: &App, st: &mut Ui) {
    let mut r: Vec<Row> = Vec::new();
    let mut entries = Vec::new();
    let locals = app.store.list();
    r.push(head(&format!("My playlists ({})", locals.len())));
    entries.push(Entry::None);
    for l in &locals {
        r.push(Row {
            id: l["id"].as_str().unwrap_or("").into(),
            title: l["name"].as_str().unwrap_or("").into(),
            sub: format!("{} tracks", l["count"].as_u64().unwrap_or(0)).into(),
            cur: false,
            head: false,
        });
        entries.push(Entry::Local(l["id"].as_str().unwrap_or("").to_string()));
    }
    if locals.is_empty() {
        r.push(head("No playlists yet. Create one above, or use “+ List” on any song."));
        entries.push(Entry::None);
    }
    r.push(head("YouTube Music library"));
    entries.push(Entry::None);
    match &st.lib {
        Some(lib) => {
            for l in lib {
                r.push(Row { id: l.id.clone().into(), title: l.title.clone().into(), sub: l.sub.clone().into(), cur: false, head: false });
                entries.push(Entry::Lib(l.id.clone()));
            }
        }
        None if app.signed_in() => {
            r.push(head("Press “Load my YouTube Music library”."));
            entries.push(Entry::None);
        }
        None => {
            r.push(head("Sign in (Account tab) to see your playlists and liked songs."));
            entries.push(Entry::None);
        }
    }
    st.entries = entries;
    w.set_pl_rows(ModelRc::new(VecModel::from(r)));
}

fn show_detail(w: &MainWindow, d: &Detail) {
    w.set_pl_title(d.title.clone().into());
    w.set_pl_info(format!("{} tracks{}", d.tracks.len(), if d.local { "" } else { "  ·  YouTube playlist" }).into());
    w.set_pl_local(d.local);
    w.set_rename_text(if d.local { d.title.clone().into() } else { "".into() });
    w.set_pl_tracks(rows(&d.tracks, None));
    w.set_pl_view(1);
}

fn open_picker(w: &MainWindow, app: &App, st: &mut Ui, tracks: Vec<Track>) {
    if tracks.is_empty() {
        return;
    }
    let lists = app.store.list();
    st.picker_ids = lists.iter().map(|l| l["id"].as_str().unwrap_or("").to_string()).collect();
    let r: Vec<Row> = lists
        .iter()
        .map(|l| Row {
            id: "".into(),
            title: l["name"].as_str().unwrap_or("").into(),
            sub: format!("{} tracks", l["count"].as_u64().unwrap_or(0)).into(),
            cur: false,
            head: false,
        })
        .collect();
    st.picker = tracks;
    w.set_picker_rows(ModelRc::new(VecModel::from(r)));
    w.set_picker_name("".into());
    w.set_picker_open(true);
}

// ---------------------------------------------------------------- public API

/// Re-register global shortcuts (Windows) and refresh the status column a moment later.
fn apply_hotkeys(wk: &slint::Weak<MainWindow>, app: &Arc<App>) {
    #[cfg(windows)]
    crate::tray::reload_hotkeys();
    let (wk, app) = (wk.clone(), app.clone());
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        let _ = wk.upgrade_in_event_loop(move |w| refresh_keys(&w, &app));
    });
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn flyout_visible() -> bool {
    MINI_VISIBLE.load(SeqCst)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn flyout_hide() {
    if !MINI_VISIBLE.swap(false, SeqCst) {
        return;
    }
    if let Some(m) = lock(&MINI).clone() {
        let _ = m.upgrade_in_event_loop(|m| {
            let _ = m.hide();
        });
    }
}

/// Opens the compact player near the tray (or closes it if it is already open).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn flyout() {
    if flyout_visible() {
        return flyout_hide();
    }
    let Some(m) = lock(&MINI).clone() else { return };
    MINI_VISIBLE.store(true, SeqCst);
    KICK.store(true, SeqCst);
    let _ = m.upgrade_in_event_loop(|m| {
        #[cfg(windows)]
        {
            let sf = m.window().scale_factor();
            let (l, t, r, b) = crate::tray::work_area();
            let (w, h) = ((340.0 * sf) as i32, (188.0 * sf) as i32);
            let margin = (12.0 * sf) as i32;
            m.window().set_position(slint::PhysicalPosition::new((r - w - margin).max(l), (b - h - margin).max(t)));
        }
        let _ = m.show();
        #[cfg(windows)]
        crate::tray::flyout_opened();
    });
}

pub fn show(tab: Option<i32>) {
    let weak = lock(&WEAK).clone();
    if let Some(wk) = weak {
        let _ = wk.upgrade_in_event_loop(move |w| {
            if let Some(t) = tab {
                w.set_tab(t);
                w.invoke_tab_changed(t);
            }
            VISIBLE.store(true, SeqCst);
            let _ = w.show();
            w.window().set_minimized(false);
        });
    }
}

/// Show the window if hidden, hide it if shown (global hotkey).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn toggle() {
    let weak = lock(&WEAK).clone();
    if let Some(wk) = weak {
        let _ = wk.upgrade_in_event_loop(|w| {
            if VISIBLE.load(SeqCst) {
                VISIBLE.store(false, SeqCst);
                let _ = w.hide();
            } else {
                VISIBLE.store(true, SeqCst);
                let _ = w.show();
                w.window().set_minimized(false);
            }
        });
    }
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn quit() {
    let _ = slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    });
}

/// Builds the window and runs the event loop until quit. Must be called on the main thread.
pub fn run(app: Arc<App>, start_hidden: bool, on_started: impl FnOnce() + 'static) -> Result<(), String> {
    let w = MainWindow::new().map_err(|e| e.to_string())?;
    *lock(&WEAK) = Some(w.as_weak());
    let st: St = Arc::new(Mutex::new(Ui::default()));
    let wk = w.as_weak();

    // ---- taskbar flyout (compact player)
    {
        let m = MiniWindow::new().map_err(|e| e.to_string())?;
        *lock(&MINI) = Some(m.as_weak());
        let a = app.clone();
        m.on_toggle(move || { let a = a.clone(); bg(move || a.player.toggle()) });
        let a = app.clone();
        m.on_next(move || { let a = a.clone(); bg(move || a.player.next()) });
        let a = app.clone();
        m.on_prev(move || { let a = a.clone(); bg(move || a.player.prev()) });
        let a = app.clone();
        m.on_seek(move |s| { let a = a.clone(); bg(move || a.player.seek(s as f64)) });
        let a = app.clone();
        m.on_set_volume(move |v| { let a = a.clone(); bg(move || a.set_volume(v.round() as i64)) });
        m.on_open_player(move || {
            flyout_hide();
            show(None);
        });
        // the Mini window must outlive this function: the event loop holds it through its weak handle only
        std::mem::forget(m);
    }

    w.window().on_close_requested(|| {
        VISIBLE.store(false, SeqCst);
        CloseRequestResponse::HideWindow
    });

    {
        let c = lock(&app.cfg);
        w.set_volume(c.volume as f32);
        w.set_radio(c.radio);
    }
    refresh_account(&w, &app);
    refresh_playlists(&w, &app, &mut lock(&st));

    // ---- player bar
    {
        let a = app.clone();
        w.on_toggle(move || {
            let a = a.clone();
            bg(move || a.player.toggle())
        });
        let a = app.clone();
        w.on_next(move || {
            let a = a.clone();
            bg(move || a.player.next())
        });
        let a = app.clone();
        w.on_prev(move || {
            let a = a.clone();
            bg(move || a.player.prev())
        });
        let a = app.clone();
        let wk2 = wk.clone();
        w.on_seek(move |s| {
            if let Some(w) = wk2.upgrade() {
                w.set_pos(s); // instant feedback; the next poll confirms
            }
            let a = a.clone();
            bg(move || a.player.seek(s as f64))
        });
        let a = app.clone();
        w.on_set_volume(move |v| {
            let a = a.clone();
            bg(move || a.set_volume(v.round() as i64))
        });
    }

    // ---- search
    {
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_search(move |q| {
            let (a2, s2) = (a.clone(), s.clone());
            let q = q.to_string();
            job(&wk2, "Searching…", move || a2.search(&q), move |w, r| match r {
                Ok(t) => {
                    w.set_results(rows(&t, None));
                    lock(&s2).results = t;
                }
                Err(e) => say(w, e),
            });
        });
        let (a, s) = (app.clone(), st.clone());
        w.on_result_play(move |i| {
            let t: Vec<Track> = lock(&s).results.iter().skip(i as usize).take(50).cloned().collect();
            let a = a.clone();
            bg(move || a.player.play_tracks(t, 0));
        });
        let (a, s) = (app.clone(), st.clone());
        w.on_result_queue(move |i| {
            if let Some(t) = lock(&s).results.get(i as usize).cloned() {
                let a = a.clone();
                bg(move || a.player.enqueue(t));
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_result_add(move |i| {
            let mut g = lock(&s);
            if let (Some(t), Some(w)) = (g.results.get(i as usize).cloned(), wk2.upgrade()) {
                open_picker(&w, &a, &mut g, vec![t]);
            }
        });
    }

    // ---- queue
    {
        let a = app.clone();
        w.on_queue_jump(move |i| {
            let a = a.clone();
            bg(move || a.player.jump(i as usize))
        });
        let a = app.clone();
        w.on_queue_remove(move |i| {
            let a = a.clone();
            bg(move || a.player.remove(i as usize))
        });
        let a = app.clone();
        w.on_queue_clear(move || {
            let a = a.clone();
            bg(move || a.player.clear())
        });
        let a = app.clone();
        w.on_radio_toggled(move |on| {
            let a = a.clone();
            bg(move || a.set_radio(on))
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_queue_add(move |i| {
            let mut g = lock(&s);
            if let (Some(t), Some(w)) = (g.queue.get(i as usize).cloned(), wk2.upgrade()) {
                open_picker(&w, &a, &mut g, vec![t]);
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_queue_save(move |name| {
            let (a2, s2, name) = (a.clone(), s.clone(), name.to_string());
            let a3 = a.clone();
            job(&wk2, "Saving…", move || a2.save_queue(if name.trim().is_empty() { "Saved queue" } else { &name }), move |w, r| match r {
                Ok(_) => {
                    w.set_queue_name("".into());
                    say(w, "Queue saved as a playlist.");
                    refresh_playlists(w, &a3, &mut lock(&s2));
                }
                Err(e) => say(w, e),
            });
        });
    }

    // ---- picker
    {
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_picker_choose(move |i| {
            let mut g = lock(&s);
            let (Some(id), Some(w)) = (g.picker_ids.get(i as usize).cloned(), wk2.upgrade()) else { return };
            let tracks = std::mem::take(&mut g.picker);
            let n = a.store.add(&id, tracks).unwrap_or(0);
            w.set_picker_open(false);
            say(&w, if n == 0 { "Already in that playlist.".to_string() } else { format!("Added {n} track(s).") });
            refresh_playlists(&w, &a, &mut g);
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_picker_create(move |name| {
            let mut g = lock(&s);
            let Some(w) = wk2.upgrade() else { return };
            let tracks = std::mem::take(&mut g.picker);
            match a.store.create(if name.trim().is_empty() { "New playlist" } else { &name }, tracks) {
                Ok(_) => say(&w, "Playlist created."),
                Err(e) => say(&w, e),
            }
            w.set_picker_open(false);
            refresh_playlists(&w, &a, &mut g);
        });
    }

    // ---- playlists
    {
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_open(move |i| {
            let entry = match lock(&s).entries.get(i as usize) {
                Some(Entry::Local(id)) => Some((true, id.clone())),
                Some(Entry::Lib(id)) => Some((false, id.clone())),
                _ => None,
            };
            match entry {
                Some((true, id)) => {
                    if let (Some(p), Some(w)) = (a.store.get(&id), wk2.upgrade()) {
                        let d = Detail { local: true, id: p.id, title: p.name, tracks: p.tracks };
                        show_detail(&w, &d);
                        lock(&s).detail = Some(d);
                    }
                }
                Some((false, id)) => {
                    let (a2, s2) = (a.clone(), s.clone());
                    job(&wk2, "Opening playlist…", move || a2.yt_open(&id), move |w, r| match r {
                        Ok((id, title, tracks)) => {
                            let d = Detail { local: false, id, title, tracks };
                            show_detail(w, &d);
                            lock(&s2).detail = Some(d);
                        }
                        Err(e) => say(w, e),
                    });
                }
                None => {}
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_open_link(move |text| {
            let (a2, s2, text) = (a.clone(), s.clone(), text.to_string());
            job(&wk2, "Opening playlist…", move || a2.yt_open(&text), move |w, r| match r {
                Ok((id, title, tracks)) => {
                    w.set_link_text("".into());
                    let d = Detail { local: false, id, title, tracks };
                    show_detail(w, &d);
                    lock(&s2).detail = Some(d);
                }
                Err(e) => say(w, e),
            });
        });
        let (a, s) = (app.clone(), st.clone());
        let wk2 = wk.clone();
        w.on_pl_back(move || {
            if let Some(w) = wk2.upgrade() {
                w.set_pl_view(0);
                let mut g = lock(&s);
                g.detail = None;
                refresh_playlists(&w, &a, &mut g);
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_create(move |name| {
            if name.trim().is_empty() {
                return;
            }
            if let Some(w) = wk2.upgrade() {
                match a.store.create(&name, vec![]) {
                    Ok(_) => {
                        w.set_new_name("".into());
                        say(&w, "Playlist created. Add songs with “+ List”.");
                    }
                    Err(e) => say(&w, e),
                }
                refresh_playlists(&w, &a, &mut lock(&s));
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_load_library(move || {
            let (a2, s2, a3) = (a.clone(), s.clone(), a.clone());
            job(&wk2, "Loading your library…", move || a2.library(), move |w, r| match r {
                Ok(l) => {
                    let mut g = lock(&s2);
                    g.lib = Some(l);
                    refresh_playlists(w, &a3, &mut g);
                }
                Err(e) => say(w, e),
            });
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_play(move |shuffle| {
            let Some((local, id)) = lock(&s).detail.as_ref().map(|d| (d.local, d.id.clone())) else { return };
            let a2 = a.clone();
            job(&wk2, "Starting…", move || if local { a2.play_local(&id, 0, shuffle) } else { a2.play_yt(&id, 0, shuffle) }, |w, r| {
                if let Err(e) = r {
                    say(w, e)
                }
            });
        });
        let (a, s) = (app.clone(), st.clone());
        let wk2 = wk.clone();
        w.on_pl_enqueue(move || {
            let Some(t) = lock(&s).detail.as_ref().map(|d| d.tracks.clone()) else { return };
            let n = t.len();
            let a = a.clone();
            bg(move || a.enqueue_all(t));
            if let Some(w) = wk2.upgrade() {
                say(&w, format!("Added {n} tracks to the queue."));
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_import(move || {
            let Some(id) = lock(&s).detail.as_ref().map(|d| d.id.clone()) else { return };
            let (a2, s2, a3) = (a.clone(), s.clone(), a.clone());
            job(&wk2, "Saving…", move || a2.import_yt(&id, None), move |w, r| match r {
                Ok(_) => {
                    say(w, "Saved to My playlists.");
                    refresh_playlists(w, &a3, &mut lock(&s2));
                }
                Err(e) => say(w, e),
            });
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_delete(move || {
            let mut g = lock(&s);
            if let (Some(d), Some(w)) = (g.detail.take(), wk2.upgrade()) {
                a.store.delete(&d.id);
                w.set_pl_view(0);
                say(&w, "Playlist deleted.");
                refresh_playlists(&w, &a, &mut g);
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_rename(move |name| {
            let mut g = lock(&s);
            let Some(w) = wk2.upgrade() else { return };
            if let Some(d) = g.detail.as_mut().filter(|d| d.local && !name.trim().is_empty()) {
                a.store.rename(&d.id, &name);
                if let Some(p) = a.store.get(&d.id) {
                    d.title = p.name;
                }
                let d2 = Detail { local: true, id: d.id.clone(), title: d.title.clone(), tracks: d.tracks.clone() };
                show_detail(&w, &d2);
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_track_play(move |i| {
            let Some((local, id)) = lock(&s).detail.as_ref().map(|d| (d.local, d.id.clone())) else { return };
            let a2 = a.clone();
            job(&wk2, "Starting…", move || if local { a2.play_local(&id, i as usize, false) } else { a2.play_yt(&id, i as usize, false) }, |w, r| {
                if let Err(e) = r {
                    say(w, e)
                }
            });
        });
        let (a, s) = (app.clone(), st.clone());
        w.on_pl_track_queue(move |i| {
            if let Some(t) = lock(&s).detail.as_ref().and_then(|d| d.tracks.get(i as usize).cloned()) {
                let a = a.clone();
                bg(move || a.player.enqueue(t));
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_track_add(move |i| {
            let mut g = lock(&s);
            let t = g.detail.as_ref().and_then(|d| d.tracks.get(i as usize).cloned());
            if let (Some(t), Some(w)) = (t, wk2.upgrade()) {
                open_picker(&w, &a, &mut g, vec![t]);
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_pl_track_remove(move |i| {
            let mut g = lock(&s);
            let Some(w) = wk2.upgrade() else { return };
            if let Some(d) = g.detail.as_mut().filter(|d| d.local) {
                if a.store.remove_at(&d.id, i as usize) {
                    if let Some(p) = a.store.get(&d.id) {
                        d.tracks = p.tracks;
                    }
                    let d2 = Detail { local: true, id: d.id.clone(), title: d.title.clone(), tracks: d.tracks.clone() };
                    show_detail(&w, &d2);
                }
            }
        });
    }

    // ---- account + phone
    {
        let wk2 = wk.clone();
        let a = app.clone();
        w.on_login_browser(move |b| {
            let (a2, a3, b) = (a.clone(), a.clone(), b.to_string());
            job(&wk2, &format!("Reading cookies from {b}… (up to a minute)"), move || a2.login_browser(&b), move |w, r| {
                refresh_account(w, &a3);
                say(w, match r {
                    Ok(()) => "Signed in.".to_string(),
                    Err(e) => e,
                });
            });
        });
        let wk2 = wk.clone();
        let a = app.clone();
        w.on_login_import(move |t| {
            let (a2, a3, t) = (a.clone(), a.clone(), t.to_string());
            job(&wk2, "Checking login…", move || a2.login_import(&t), move |w, r| {
                refresh_account(w, &a3);
                match r {
                    Ok(()) => {
                        w.set_cookie_text("".into());
                        say(w, "Signed in.");
                    }
                    Err(e) => say(w, e),
                }
            });
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_logout(move || {
            a.logout();
            if let Some(w) = wk2.upgrade() {
                lock(&s).lib = None;
                refresh_account(&w, &a);
                refresh_playlists(&w, &a, &mut lock(&s));
                say(&w, "Signed out. Saved cookies were deleted.");
            }
        });
        let (a, wk2) = (app.clone(), wk.clone());
        w.on_keys_apply(move || {
            let Some(w) = wk2.upgrade() else { return };
            let edits: Vec<String> = w.get_key_edit().iter().map(|s| s.trim().to_string()).collect();
            // validate everything first: nothing is saved if one entry is wrong
            let mut seen: Vec<(u32, u32)> = vec![];
            for (i, (_, label, _)) in hotkeys::ACTIONS.iter().enumerate() {
                match hotkeys::parse(edits.get(i).map(String::as_str).unwrap_or("")) {
                    Err(e) => return w.set_keys_note(format!("{label}: {e}").into()),
                    Ok(Some(c)) => {
                        if seen.contains(&(c.mods, c.vk)) {
                            return w.set_keys_note(format!("{label}: this combination is used twice").into());
                        }
                        seen.push((c.mods, c.vk));
                    }
                    Ok(None) => {}
                }
            }
            {
                let mut c = lock(&a.cfg);
                for (i, (act, _, _)) in hotkeys::ACTIONS.iter().enumerate() {
                    c.hotkeys.insert((*act).to_string(), edits[i].clone());
                }
                c.save();
            }
            w.set_keys_note("Saved.".into());
            apply_hotkeys(&wk2, &a);
        });
        let (a, wk2) = (app.clone(), wk.clone());
        w.on_keys_reset(move || {
            {
                let mut c = lock(&a.cfg);
                c.hotkeys.clear();
                c.save();
            }
            if let Some(w) = wk2.upgrade() {
                load_key_edits(&w, &a);
                w.set_keys_note("Defaults restored.".into());
            }
            apply_hotkeys(&wk2, &a);
        });
        let (a, wk2) = (app.clone(), wk.clone());
        w.on_reset_pairing(move || {
            {
                let mut c = lock(&a.cfg);
                c.token = crate::util::new_token();
                c.save();
            }
            if let Some(w) = wk2.upgrade() {
                refresh_pairing(&w, &a);
                say(&w, "New pairing code created. Previously paired phones must scan again.");
            }
        });
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        w.on_tab_changed(move |t| {
            if let Some(w) = wk2.upgrade() {
                w.set_status("".into());
                match t {
                    2 => refresh_playlists(&w, &a, &mut lock(&s)),
                    4 => refresh_pairing(&w, &a),
                    5 => load_key_edits(&w, &a),
                    _ => {}
                }
            }
        });
    }

    // ---- poller: only works while the window is visible
    {
        let (a, s, wk2) = (app.clone(), st.clone(), wk.clone());
        std::thread::Builder::new()
            .name("ui-poll".into())
            .spawn(move || loop {
                for _ in 0..10 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    if KICK.swap(false, SeqCst) {
                        break;
                    }
                }
                if !VISIBLE.load(SeqCst) && !MINI_VISIBLE.load(SeqCst) {
                    continue;
                }
                let known = lock(&s).qver;
                let snap = a.player.snapshot(known);
                let s2 = s.clone();
                if wk2.upgrade_in_event_loop(move |w| {
                    apply_snapshot(&w, &s2, &snap);
                    if MINI_VISIBLE.load(SeqCst) {
                        if let Some(m) = lock(&MINI).as_ref().and_then(|m| m.upgrade()) {
                            apply_mini(&m, &s2, &snap);
                        }
                    }
                }).is_err() {
                    return; // event loop is gone
                }
            })
            .map_err(|e| e.to_string())?;
    }

    if !start_hidden {
        VISIBLE.store(true, SeqCst);
        w.show().map_err(|e| e.to_string())?;
    }
    on_started();
    log("native window ready");
    slint::run_event_loop_until_quit().map_err(|e| e.to_string())
}

fn apply_snapshot(w: &MainWindow, st: &St, snap: &Value) {
    let mut g = lock(st);
    let mut queue_dirty = false;
    if let Some(q) = snap["queue"].as_array() {
        g.queue = q.iter().filter_map(Track::from_json).collect();
        g.qver = snap["qver"].as_u64();
        queue_dirty = true;
    }
    let idx = snap["idx"].as_u64().map(|i| i as usize);
    if idx != g.idx {
        g.idx = idx;
        queue_dirty = true;
    }
    if queue_dirty {
        w.set_queue(rows(&g.queue, idx));
    }
    let cur = idx.and_then(|i| g.queue.get(i));
    w.set_np_title(cur.map(|t| t.title.clone()).unwrap_or_default().into());
    let sub = match (snap["error"].as_str(), snap["alive"].as_bool()) {
        (Some(e), _) => e.to_string(),
        _ if snap["loading"].as_bool() == Some(true) => "Loading… (first start can take ~10 s)".to_string(),
        (None, Some(false)) => "Player engine is starting…".to_string(),
        _ => cur.map(|t| t.artist.clone()).unwrap_or_default(),
    };
    w.set_np_sub(sub.into());
    w.set_playing(snap["playing"].as_bool().unwrap_or(false));
    w.set_pos(snap["pos"].as_f64().unwrap_or(0.0) as f32);
    w.set_dur(snap["dur"].as_f64().unwrap_or(0.0) as f32);
    if let Some(v) = snap["vol"].as_f64() {
        if (w.get_volume() as f64 - v).abs() > 1.0 {
            w.set_volume(v as f32);
        }
    }
    if let Some(r) = snap["radio"].as_bool() {
        w.set_radio(r);
    }
}

fn apply_mini(m: &MiniWindow, st: &St, snap: &Value) {
    let g = lock(st);
    let cur = g.idx.and_then(|i| g.queue.get(i));
    m.set_np_title(cur.map(|t| t.title.clone()).unwrap_or_default().into());
    let sub = match snap["error"].as_str() {
        Some(e) => e.to_string(),
        None if snap["loading"].as_bool() == Some(true) => "Loading...".to_string(),
        None => cur.map(|t| t.artist.clone()).unwrap_or_default(),
    };
    m.set_np_sub(sub.into());
    m.set_playing(snap["playing"].as_bool().unwrap_or(false));
    m.set_pos(snap["pos"].as_f64().unwrap_or(0.0) as f32);
    m.set_dur(snap["dur"].as_f64().unwrap_or(0.0) as f32);
    if let Some(v) = snap["vol"].as_f64() {
        if (m.get_volume() as f64 - v).abs() > 1.0 {
            m.set_volume(v as f32);
        }
    }
}

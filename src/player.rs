//! mpv supervisor + queue engine.
//!
//! mpv runs headless (audio only) and is driven over its JSON IPC. Two IPC
//! connections are used on purpose: one is owned by the event thread (reads only),
//! the other does request/response under a mutex. On Windows a synchronous pipe
//! handle serialises reads and writes, so sharing one handle between a blocked
//! reader and a writer would deadlock.
use crate::util::{self, lock, log, now_ms};
use crate::ytm::{self, Track};
use crate::resolver;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant},
};

pub trait Conn: Read + Write + Send {}
impl<T: Read + Write + Send> Conn for T {}

struct CmdConn(BufReader<Box<dyn Conn>>);

#[derive(Default)]
struct State {
    queue: Vec<Track>,
    qver: u64,
    idx: Option<usize>,
    paused: bool,
    idle: bool,
    loading: bool,
    duration: f64,
    last_pos: f64,
    volume: i64,
    error: Option<String>,
    fails: u32,
    retried: bool,
    alive: bool,
}

pub struct Player {
    st: Mutex<State>,
    cmd: Mutex<Option<CmdConn>>,
    child: Mutex<Option<Child>>,
    rid: AtomicU64,
    inflight_since: AtomicU64,
    quit: AtomicBool,
    radio_enabled: AtomicBool,
    radio_busy: AtomicBool,
    loadfile_has_index: AtomicBool,
    me: Mutex<Weak<Player>>,
    /// bumped on every play request; stale async resolves are dropped
    play_gen: AtomicU64,
    /// set when playback keeps failing; the yt-dlp updater thread watches this
    pub trouble: AtomicBool,
    mpv: PathBuf,
    ipc_path: String,
    cookies: String,
}

const MAX_QUEUE: usize = 500;

impl Player {
    pub fn new(volume: i64, radio: bool, cookies: &str) -> Arc<Player> {
        let pid = std::process::id();
        #[cfg(windows)]
        let ipc_path = format!(r"\\.\pipe\ytmlite-{pid}");
        #[cfg(not(windows))]
        let ipc_path = std::env::temp_dir().join(format!("ytmlite-{pid}.sock")).to_string_lossy().into_owned();
        let p = Arc::new(Player {
            st: Mutex::new(State { volume, idle: true, ..Default::default() }),
            cmd: Mutex::new(None),
            child: Mutex::new(None),
            rid: AtomicU64::new(0),
            inflight_since: AtomicU64::new(0),
            quit: AtomicBool::new(false),
            radio_enabled: AtomicBool::new(radio),
            radio_busy: AtomicBool::new(false),
            loadfile_has_index: AtomicBool::new(true),
            me: Mutex::new(Weak::new()),
            play_gen: AtomicU64::new(0),
            trouble: AtomicBool::new(false),
            mpv: util::find_bin("mpv"),
            ipc_path,
            cookies: cookies.to_string(),
        });
        *lock(&p.me) = Arc::downgrade(&p);
        p
    }

    pub fn start(self: &Arc<Self>) {
        let p = self.clone();
        std::thread::Builder::new().name("supervisor".into()).spawn(move || p.supervise()).ok();
        let p = self.clone();
        std::thread::Builder::new().name("watchdog".into()).spawn(move || p.watchdog()).ok();
    }

    pub fn shutdown(&self) {
        self.quit.store(true, SeqCst);
        self.kill_child();
    }

    fn kill_child(&self) {
        if let Some(mut c) = lock(&self.child).take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    // ---------------------------------------------------------------- supervision

    fn supervise(self: Arc<Self>) {
        let mut backoff = 1u64;
        let mut level = 0;
        while !self.quit.load(SeqCst) {
            let t0 = Instant::now();
            let p = self.clone();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || p.run_once(level)));
            self.mark_dead();
            if self.quit.load(SeqCst) {
                break;
            }
            let ran = t0.elapsed();
            match r {
                Ok(Err(e)) => log(format!("mpv session ended: {e}")),
                Err(_) => log("mpv session panicked; restarting"),
                Ok(Ok(())) => log("mpv exited"),
            }
            if ran < Duration::from_secs(3) {
                level = 1; // died instantly: retry with the most conservative option set
            } else {
                backoff = 1;
            }
            std::thread::sleep(Duration::from_secs(backoff));
            backoff = (backoff * 2).min(15);
        }
    }

    fn mark_dead(&self) {
        *lock(&self.cmd) = None;
        self.kill_child();
        let mut s = lock(&self.st);
        s.alive = false;
        s.loading = false;
    }

    /// Call after sign-in / sign-out: cached stream URLs were resolved under the old identity.
    pub fn apply_cookies(&self) {
        resolver::clear();
    }

    pub fn queue_tracks(&self) -> Vec<Track> {
        lock(&self.st).queue.clone()
    }

    fn mpv_args(&self, level: u8) -> Vec<String> {
        let mut a: Vec<String> = [
            "--no-config", "--idle=yes", "--no-video", "--force-window=no",
        ]
        .map(String::from)
        .to_vec();
        a.push(format!("--input-ipc-server={}", self.ipc_path));
        a.push("--ytdl=no".into()); // we resolve stream URLs ourselves (resolver.rs)
        #[cfg(windows)]
        if level == 0 {
            a.push("--input-media-keys=no".into()); // handled by RegisterHotKey in tray.rs
        }
        #[cfg(not(windows))]
        if level == 0 {
            // media keys: mpv reports them to us as IPC "client-message" events (see event_loop)
            let conf = util::config_dir().join("input.conf");
            let _ = std::fs::write(&conf, "PLAYPAUSE script-message ytm toggle\nPLAY script-message ytm toggle\nPAUSE script-message ytm toggle\nNEXT script-message ytm next\nPREV script-message ytm prev\n");
            a.push(format!("--input-conf={}", conf.display()));
            a.push("--input-media-keys=yes".into());
        }
        if level == 0 {
            a.extend(
                [
                    "--audio-display=no", "--osc=no", "--no-input-default-bindings",
                    "--cache=yes", "--cache-secs=60",
                    "--demuxer-max-bytes=4MiB", "--demuxer-max-back-bytes=512KiB",
                    "--msg-level=all=warn",
                ]
                .map(String::from),
            );
        }
        a
    }

    fn run_once(self: &Arc<Self>, level: u8) -> Result<(), String> {
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.ipc_path);

        let mut cmd = Command::new(&self.mpv);
        // mpv warnings/errors go to mpv.log (rewritten on each engine start) so failures are diagnosable
        let errf = std::fs::File::create(util::config_dir().join("mpv.log")).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
        cmd.args(self.mpv_args(level)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(errf);
        util::no_window(&mut cmd);
        // let mpv's ytdl hook find yt-dlp / deno shipped next to us
        let old = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![util::exe_dir()];
        paths.extend(util::extra_bin_dirs());
        paths.extend(std::env::split_paths(&old));
        if let Ok(p) = std::env::join_paths(paths) {
            cmd.env("PATH", p);
        }
        let child = cmd.spawn().map_err(|e| {
            let m = format!("Cannot start mpv ({}): {e}. Run setup.ps1 or put mpv.exe next to ytm-lite.exe.", self.mpv.display());
            lock(&self.st).error = Some(m.clone());
            m
        })?;
        #[cfg(windows)]
        crate::winutil::kill_on_exit(&child);
        *lock(&self.child) = Some(child);

        // connect: two connections, retrying while mpv creates the pipe
        let ev = self.connect_retry()?;
        let cm = self.connect_retry()?;
        let mut ev = ev;
        for (i, name) in ["pause", "duration", "volume", "idle-active"].iter().enumerate() {
            let m = json!({"command": ["observe_property", i + 1, name]}).to_string() + "\n";
            ev.write_all(m.as_bytes()).map_err(|e| e.to_string())?;
        }
        *lock(&self.cmd) = Some(CmdConn(BufReader::new(cm)));

        let (vol, resume) = {
            let mut s = lock(&self.st);
            s.alive = true;
            s.error = None;
            (s.volume, s.idx.filter(|_| !s.idle || s.loading).map(|i| (i, s.last_pos, s.paused)))
        };
        let _ = self.command(vec![json!("set_property"), json!("volume"), json!(vol)]);
        if let Some((i, pos, paused)) = resume {
            log(format!("resuming track {i} at {pos:.0}s after restart"));
            self.play_index(i, Some(pos));
            if paused {
                let _ = self.command(vec![json!("set_property"), json!("pause"), json!(true)]);
            }
        }
        self.event_loop(ev);
        Ok(())
    }

    fn connect_retry(&self) -> Result<Box<dyn Conn>, String> {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(c) = lock(&self.child).as_mut() {
                if let Ok(Some(st)) = c.try_wait() {
                    return Err(format!("mpv exited early ({st})"));
                }
            }
            match open_ipc(&self.ipc_path) {
                Ok(c) => return Ok(c),
                Err(e) if Instant::now() > deadline => return Err(format!("ipc connect: {e}")),
                Err(_) => std::thread::sleep(Duration::from_millis(80)),
            }
        }
    }

    /// Kills mpv if a command has been stuck for too long; the broken pipe then
    /// unblocks everything and the supervisor restarts it.
    fn watchdog(self: Arc<Self>) {
        let mut tick = 0u32;
        while !self.quit.load(SeqCst) {
            std::thread::sleep(Duration::from_secs(2));
            tick += 1;
            // keep the resume position fresh even when no UI is polling
            if tick % 5 == 0 {
                let playing = {
                    let s = lock(&self.st);
                    s.alive && !s.idle && !s.loading
                };
                if playing {
                    if let Some(p) = self.command(vec![json!("get_property"), json!("time-pos")]).ok().and_then(|v| v.as_f64()) {
                        lock(&self.st).last_pos = p;
                    }
                }
            }
            let since = self.inflight_since.load(SeqCst);
            if since != 0 && now_ms().saturating_sub(since) > 8000 {
                log("watchdog: mpv unresponsive, killing it");
                self.kill_child();
                self.inflight_since.store(0, SeqCst);
            }
        }
    }

    // ---------------------------------------------------------------- IPC

    fn command(&self, args: Vec<Value>) -> Result<Value, String> {
        let mut g = lock(&self.cmd);
        let c = g.as_mut().ok_or("player is not running")?;
        let id = self.rid.fetch_add(1, SeqCst) + 1;
        let msg = json!({"command": args, "request_id": id}).to_string() + "\n";
        self.inflight_since.store(now_ms(), SeqCst);
        let res: Result<Value, String> = (|| {
            c.0.get_mut().write_all(msg.as_bytes()).map_err(|e| e.to_string())?;
            let mut line = String::new();
            loop {
                line.clear();
                if c.0.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
                    return Err("ipc closed".to_string());
                }
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if v["request_id"].as_u64() == Some(id) {
                        return Ok(v);
                    }
                }
            }
        })();
        self.inflight_since.store(0, SeqCst);
        match res {
            Err(e) => {
                *g = None; // connection is unusable; supervisor will rebuild
                Err(e)
            }
            Ok(v) if v["error"] == "success" => Ok(v["data"].clone()),
            Ok(v) => Err(v["error"].as_str().unwrap_or("mpv error").to_string()),
        }
    }

    fn event_loop(self: &Arc<Self>, conn: Box<dyn Conn>) {
        let mut r = BufReader::new(conn);
        let mut line = String::new();
        loop {
            line.clear();
            match r.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            match v["event"].as_str() {
                Some("property-change") => self.on_prop(&v),
                Some("start-file") => lock(&self.st).loading = true,
                Some("file-loaded") => {
                    let mut s = lock(&self.st);
                    s.loading = false;
                    s.fails = 0;
                    s.error = None;
                    drop(s);
                    self.prefetch_next();
                }
                Some("end-file") => self.on_end(&v),
                Some("client-message") if v["args"][0] == "ytm" => {
                    let act = v["args"][1].as_str().unwrap_or("").to_string();
                    log(format!("media key: {act}"));
                    let p = self.clone();
                    // never block the event thread on a command round-trip
                    std::thread::spawn(move || match act.as_str() {
                        "toggle" => p.toggle(),
                        "next" => p.next(),
                        "prev" => p.prev(),
                        _ => {}
                    });
                }
                _ => {}
            }
        }
    }

    fn on_prop(&self, v: &Value) {
        let d = &v["data"];
        let mut s = lock(&self.st);
        match v["name"].as_str().unwrap_or("") {
            "pause" => s.paused = d.as_bool().unwrap_or(false),
            "duration" => s.duration = d.as_f64().unwrap_or(0.0),
            "volume" => {
                if let Some(x) = d.as_f64() {
                    s.volume = x.round() as i64
                }
            }
            "idle-active" => s.idle = d.as_bool().unwrap_or(true),
            _ => {}
        }
    }

    fn on_end(self: &Arc<Self>, v: &Value) {
        match v["reason"].as_str() {
            Some("eof") => {
                // an eof that arrives while a new load is pending belongs to the old track
                if !lock(&self.st).loading {
                    self.advance();
                }
            }
            Some("error") => {
                let (fails, retry_at, title) = {
                    let mut s = lock(&self.st);
                    s.fails += 1;
                    s.loading = false;
                    let title = s.idx.and_then(|i| s.queue.get(i)).map(|t| t.title.clone()).unwrap_or_default();
                    s.error = Some(format!("Couldn't play \u{201c}{title}\u{201d}"));
                    // stream URLs expire or get rejected (403): retry the same track once with a fresh URL
                    let retry = (!s.retried).then(|| s.idx).flatten();
                    if retry.is_some() {
                        s.retried = true;
                    }
                    (s.fails, retry.map(|i| (i, s.last_pos)), title)
                };
                log(format!("playback error on '{title}' (fail #{fails})"));
                if let Some((i, pos)) = retry_at {
                    // the cached stream URL may be stale/blocked: resolve a fresh one
                    if let Some(id) = lock(&self.st).queue.get(i).map(|t| t.id.clone()) {
                        resolver::forget(&id);
                    }
                    self.play_index(i, Some(pos));
                    return;
                }
                if fails >= 2 {
                    self.trouble.store(true, SeqCst);
                }
                if fails < 4 {
                    self.advance();
                } else {
                    let mut s = lock(&self.st);
                    s.idle = true;
                }
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- queue logic

    /// Starts playback of queue[i]. Returns at once: the stream URL is resolved on a worker
    /// thread, and the UI shows "Loading" meanwhile. A newer request cancels an older one.
    fn play_index(&self, i: usize, start: Option<f64>) {
        let id = {
            let mut s = lock(&self.st);
            let Some(t) = s.queue.get(i) else { return };
            let id = t.id.clone();
            s.duration = t.dur as f64;
            s.idx = Some(i);
            s.loading = true;
            s.error = None;
            s.last_pos = start.unwrap_or(0.0);
            id
        };
        let gen = self.play_gen.fetch_add(1, SeqCst) + 1;
        let Some(me) = lock(&self.me).upgrade() else { return };
        std::thread::Builder::new()
            .name("resolve".into())
            .spawn(move || {
                let r = resolver::resolve(&id, &me.cookies);
                if me.play_gen.load(SeqCst) != gen {
                    return; // user moved on
                }
                match r {
                    Ok(res) => me.load_resolved(i, &id, res, start, gen),
                    Err(e) => me.resolve_failed(i, &id, e, gen),
                }
            })
            .ok();
    }

    fn load_resolved(self: &Arc<Self>, i: usize, id: &str, res: resolver::Resolved, start: Option<f64>, gen: u64) {
        let _ = self.command(vec![json!("set_property"), json!("pause"), json!(false)]);
        let mut opts = format!("start={:.1}", start.unwrap_or(0.0));
        if !res.user_agent.is_empty() {
            opts.push_str(&format!(",user-agent=%{}%{}", res.user_agent.len(), res.user_agent));
        }
        // mpv >= 0.38 takes an index argument before the options; older versions don't.
        let new_form = self.loadfile_has_index.load(SeqCst);
        let mk = |idx: bool| {
            let mut a = vec![json!("loadfile"), json!(res.url), json!("replace")];
            if idx {
                a.push(json!(-1));
            }
            a.push(json!(opts));
            a
        };
        let mut r = self.command(mk(new_form));
        if new_form && matches!(&r, Err(e) if e.contains("invalid parameter")) {
            self.loadfile_has_index.store(false, SeqCst);
            r = self.command(mk(false));
        }
        if let Err(e) = r {
            let _ = i;
            resolver::forget(id);
            self.resolve_failed(i, id, format!("player: {e}"), gen);
        }
    }

    fn resolve_failed(self: &Arc<Self>, i: usize, id: &str, e: String, gen: u64) {
        resolver::forget(id);
        log(format!("cannot play {id}: {e}"));
        let fails = {
            let mut s = lock(&self.st);
            if s.idx != Some(i) {
                return;
            }
            s.fails += 1;
            s.loading = false;
            s.error = Some(e);
            s.fails
        };
        if fails >= 2 {
            self.trouble.store(true, SeqCst); // makes the updater refresh yt-dlp
        }
        // a failing track is skipped, but not forever
        if fails < 4 && self.play_gen.load(SeqCst) == gen {
            self.advance();
        } else {
            lock(&self.st).idle = true;
        }
    }

    /// Warm the cache for the next track so the switch is instant.
    fn prefetch_next(&self) {
        let id = {
            let s = lock(&self.st);
            s.idx.and_then(|i| s.queue.get(i + 1)).map(|t| t.id.clone())
        };
        if let Some(id) = id {
            if resolver::cached(&id).is_none() {
                let cb = self.cookies.clone();
                std::thread::Builder::new().name("prefetch".into()).spawn(move || { let _ = resolver::resolve(&id, &cb); }).ok();
            }
        }
    }

    fn play_fresh(&self, i: usize) {
        {
            let mut s = lock(&self.st);
            s.retried = false;
            s.fails = 0;
        }
        self.play_index(i, None);
    }

    fn advance(self: &Arc<Self>) {
        let (next, last_id) = {
            let mut s = lock(&self.st);
            s.retried = false;
            let n = s.idx.map(|i| i + 1).filter(|n| *n < s.queue.len());
            (n, s.idx.and_then(|i| s.queue.get(i)).map(|t| t.id.clone()))
        };
        if let Some(n) = next {
            self.play_index(n, None);
        } else if self.radio_enabled.load(SeqCst) && last_id.is_some() {
            self.start_radio(last_id.unwrap_or_default());
        } else {
            lock(&self.st).idle = true;
        }
    }

    fn start_radio(self: &Arc<Self>, seed: String) {
        if self.radio_busy.swap(true, SeqCst) {
            return;
        }
        let p = self.clone();
        std::thread::spawn(move || {
            let r = ytm::radio(&seed);
            let first_new = {
                let mut s = lock(&p.st);
                match r {
                    Ok(tracks) => {
                        let have: std::collections::HashSet<String> = s.queue.iter().map(|t| t.id.clone()).collect();
                        let before = s.queue.len();
                        for t in tracks.into_iter().filter(|t| !have.contains(&t.id)).take(25) {
                            if s.queue.len() < MAX_QUEUE {
                                s.queue.push(t);
                            }
                        }
                        s.qver += 1;
                        (s.queue.len() > before).then_some(before)
                    }
                    Err(e) => {
                        log(format!("radio failed: {e}"));
                        None
                    }
                }
            };
            match first_new {
                Some(i) => p.play_index(i, None),
                None => lock(&p.st).idle = true,
            }
            p.radio_busy.store(false, SeqCst);
        });
    }

    // ---------------------------------------------------------------- public API

    pub fn play_tracks(&self, tracks: Vec<Track>, start: usize) {
        let tracks: Vec<Track> = tracks.into_iter().take(MAX_QUEUE).collect();
        if tracks.is_empty() {
            return;
        }
        let i = start.min(tracks.len() - 1);
        {
            let mut s = lock(&self.st);
            s.queue = tracks;
            s.qver += 1;
        }
        self.play_fresh(i);
    }

    pub fn enqueue(&self, t: Track) {
        let (start_now, i) = {
            let mut s = lock(&self.st);
            if s.queue.len() >= MAX_QUEUE {
                return;
            }
            let was_idle = s.idle && !s.loading;
            s.queue.push(t);
            s.qver += 1;
            let last = s.queue.len() - 1;
            // if the queue had finished, start with the newly added track
            (was_idle, last)
        };
        if start_now {
            self.play_fresh(i);
        }
    }

    pub fn jump(&self, i: usize) {
        self.play_fresh(i);
    }

    pub fn next(self: &Arc<Self>) {
        let n = {
            let s = lock(&self.st);
            s.idx.map(|i| i + 1).filter(|n| *n < s.queue.len())
        };
        match n {
            Some(n) => self.play_fresh(n),
            None => self.advance(),
        }
    }

    pub fn prev(&self) {
        let (pos, idx) = {
            let s = lock(&self.st);
            (s.last_pos, s.idx)
        };
        let live = self.command(vec![json!("get_property"), json!("time-pos")]).ok().and_then(|v| v.as_f64()).unwrap_or(pos);
        match idx {
            Some(i) if live > 3.0 || i == 0 => self.play_fresh(i),
            Some(i) => self.play_fresh(i - 1),
            None => {}
        }
    }

    pub fn toggle(&self) {
        let replay = {
            let s = lock(&self.st);
            (s.idle && !s.loading && !s.queue.is_empty()).then(|| s.idx.unwrap_or(0))
        };
        match replay {
            Some(i) => self.play_fresh(i),
            None => {
                let _ = self.command(vec![json!("cycle"), json!("pause")]);
            }
        }
    }

    pub fn seek(&self, pos: f64) {
        let _ = self.command(vec![json!("seek"), json!(pos.max(0.0)), json!("absolute")]);
    }

    pub fn volume(&self) -> i64 {
        lock(&self.st).volume
    }

    /// (title - artist, is playing) without touching mpv; used for the tray tooltip.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn now_playing(&self) -> (Option<String>, bool) {
        let s = lock(&self.st);
        let t = s.idx.and_then(|i| s.queue.get(i)).map(|t| if t.artist.is_empty() { t.title.clone() } else { format!("{} - {}", t.title, t.artist) });
        (t, s.alive && !s.idle && !s.paused && !s.loading)
    }

    pub fn set_volume(&self, v: i64) -> i64 {
        let v = v.clamp(0, 100);
        lock(&self.st).volume = v;
        let _ = self.command(vec![json!("set_property"), json!("volume"), json!(v)]);
        v
    }

    pub fn set_radio(&self, on: bool) {
        self.radio_enabled.store(on, SeqCst);
    }

    pub fn remove(&self, i: usize) {
        enum Act {
            Nothing,
            Play(usize),
            Stop,
        }
        let act = {
            let mut s = lock(&self.st);
            if i >= s.queue.len() {
                return;
            }
            s.queue.remove(i);
            s.qver += 1;
            match s.idx {
                Some(c) if i < c => {
                    s.idx = Some(c - 1);
                    Act::Nothing
                }
                Some(c) if i == c && c < s.queue.len() => Act::Play(c),
                Some(c) if i == c => {
                    s.idx = None;
                    Act::Stop
                }
                _ => Act::Nothing,
            }
        };
        match act {
            Act::Play(c) => self.play_fresh(c),
            Act::Stop => {
                self.play_gen.fetch_add(1, SeqCst);
                lock(&self.st).loading = false;
                let _ = self.command(vec![json!("stop")]);
            }
            Act::Nothing => {}
        }
    }

    pub fn clear(&self) {
        {
            let mut s = lock(&self.st);
            s.queue.clear();
            s.idx = None;
            s.qver += 1;
            s.error = None;
            s.loading = false;
        }
        self.play_gen.fetch_add(1, SeqCst);
        let _ = self.command(vec![json!("stop")]);
    }

    pub fn snapshot(&self, client_qver: Option<u64>) -> Value {
        let (alive, idle) = {
            let s = lock(&self.st);
            (s.alive, s.idle)
        };
        if alive && !idle {
            if let Some(p) = self.command(vec![json!("get_property"), json!("time-pos")]).ok().and_then(|v| v.as_f64()) {
                lock(&self.st).last_pos = p;
            }
        }
        let s = lock(&self.st);
        let mut v = json!({
            "alive": s.alive,
            "playing": s.alive && !s.idle && !s.paused && !s.loading,
            "loading": s.loading,
            "paused": s.paused,
            "idle": s.idle,
            "pos": if s.idle { 0.0 } else { s.last_pos },
            "dur": s.duration,
            "vol": s.volume,
            "idx": s.idx,
            "qver": s.qver,
            "error": s.error,
            "radio": self.radio_enabled.load(SeqCst),
        });
        if client_qver != Some(s.qver) {
            v["queue"] = Value::Array(s.queue.iter().map(Track::to_json).collect());
        }
        v
    }
}

fn open_ipc(path: &str) -> std::io::Result<Box<dyn Conn>> {
    #[cfg(windows)]
    {
        Ok(Box::new(std::fs::OpenOptions::new().read(true).write(true).open(path)?))
    }
    #[cfg(unix)]
    {
        Ok(Box::new(std::os::unix::net::UnixStream::connect(path)?))
    }
}

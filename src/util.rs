use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Lock that survives poisoning (a panicked thread must not take the app down).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    let d = base.unwrap_or_else(|| PathBuf::from(".")).join("YTMLite");
    let _ = fs::create_dir_all(&d);
    d
}

/// Tiny size-capped file logger.
pub fn log(msg: impl AsRef<str>) {
    static L: Mutex<()> = Mutex::new(());
    let _g = lock(&L);
    let p = config_dir().join("log.txt");
    if fs::metadata(&p).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = fs::rename(&p, config_dir().join("log.old.txt"));
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "[{}] {}", now_secs(), msg.as_ref());
    }
    #[cfg(debug_assertions)]
    eprintln!("[log] {}", msg.as_ref());
}

/// Directory containing our own executable.
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Where Homebrew puts tools; GUI apps started at login do not inherit a shell PATH.
pub fn extra_bin_dirs() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        vec![PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]
    } else {
        vec![]
    }
}

/// Prefer a binary shipped next to our exe, then Homebrew dirs, else rely on PATH.
pub fn find_bin(name: &str) -> PathBuf {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let mut dirs = vec![exe_dir()];
    dirs.extend(extra_bin_dirs());
    for d in dirs {
        let p = d.join(&file);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from(file)
}

/// Open a *file* (e.g. the log) with the OS default handler. Never used for web pages.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn open_file(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(path).spawn();
    }
}

/// Single-instance guard via an advisory file lock that the OS drops when we die.
pub fn single_instance() -> bool {
    let Ok(f) = fs::OpenOptions::new().create(true).write(true).truncate(false).open(config_dir().join("lock")) else { return true };
    match f.try_lock() {
        Ok(()) => {
            std::mem::forget(f); // keep the lock for the process lifetime
            true
        }
        Err(_) => false,
    }
}

/// Second launch: tell the running instance (over loopback) to show its window.
pub fn poke_running_instance() {
    use std::io::Write;
    let Ok(s) = fs::read_to_string(config_dir().join("config.json")) else { return };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) else { return };
    let port = v["port"].as_u64().unwrap_or(8765);
    let token = v["token"].as_str().unwrap_or("");
    for p in port..port + 10 {
        let Ok(mut c) = std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], p as u16)), Duration::from_millis(300)) else { continue };
        let body = "{}";
        let req = format!(
            "POST /api/ui/show HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = c.set_write_timeout(Some(Duration::from_secs(2)));
        if c.write_all(req.as_bytes()).is_ok() {
            let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 64];
            let _ = std::io::Read::read(&mut c, &mut buf);
            return;
        }
    }
}

/// After a crash an old mpv may still hold the audio device; ours are recognisable by their IPC path.
#[cfg(unix)]
pub fn kill_stale_mpv() {
    let _ = Command::new("pkill").args(["-f", "input-ipc-server=.*ytmlite-"]).status();
}

pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Run a command, capture stdout, kill it after `secs`.
pub fn run_capture(mut cmd: Command, secs: u64) -> Result<String, String> {
    no_window(&mut cmd);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("spawn failed: {e}"))?;
    let mut out = child.stdout.take().ok_or("no stdout")?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.by_ref().take(16 * 1024 * 1024).read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timed out".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let buf = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn new_token() -> String {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).expect("os rng");
    hex(&b)
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Fisher-Yates with OS randomness.
pub fn shuffle<T>(v: &mut [T]) {
    for i in (1..v.len()).rev() {
        let mut b = [0u8; 4];
        getrandom::getrandom(&mut b).ok();
        let j = (u32::from_le_bytes(b) as usize) % (i + 1);
        v.swap(i, j);
    }
}

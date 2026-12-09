//! Resolves a video id to a direct audio stream URL with one `yt-dlp` call.
//!
//! mpv's built-in ytdl hook dumps *all* formats as JSON (slow, 8 s+ on a cold start) and hides
//! errors. Asking yt-dlp for a single format is ~4x faster, can time out, and its error text can
//! be shown to the user. Results are cached until the URL's own `expire=` timestamp.
use crate::util::{self, lock, log, now_secs};
use std::{
    collections::HashMap,
    io::Read,
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct Resolved {
    pub url: String,
    pub user_agent: String,
    expires: u64,
}

static CACHE: Mutex<Option<HashMap<String, Resolved>>> = Mutex::new(None);
const TIMEOUT_SECS: u64 = 45;

pub fn clear() {
    *lock(&CACHE) = None;
}

pub fn forget(id: &str) {
    if let Some(m) = lock(&CACHE).as_mut() {
        m.remove(id);
    }
}

pub fn cached(id: &str) -> Option<Resolved> {
    let g = lock(&CACHE);
    g.as_ref()?.get(id).filter(|r| r.expires > now_secs() + 120).cloned()
}

/// `cookies_browser`: optional browser name from config, used only when we have no saved login.
pub fn resolve(id: &str, cookies_browser: &str) -> Result<Resolved, String> {
    if let Some(r) = cached(id) {
        return Ok(r);
    }
    let first = attempt(id, cookies_browser, true);
    // a stale/rejected login must not make every track fail: retry once anonymously
    let out = match first {
        Err(e) if crate::auth::cookie_file().is_some() && !e.contains("timed out") => {
            log(format!("resolve {id} with login failed ({e}); retrying without cookies"));
            attempt(id, cookies_browser, false).map_err(|e2| format!("{e2}"))
        }
        other => other,
    }?;
    let mut g = lock(&CACHE);
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() >= 32 {
        let now = now_secs();
        m.retain(|_, r| r.expires > now);
        if m.len() >= 32 {
            m.clear();
        }
    }
    m.insert(id.to_string(), out.clone());
    Ok(out)
}

fn attempt(id: &str, cookies_browser: &str, use_login: bool) -> Result<Resolved, String> {
    let mut c = Command::new(util::find_bin("yt-dlp"));
    c.args(["--no-warnings", "--no-playlist", "--no-cache-dir", "-f", "bestaudio/best"])
        .args(["-O", "%(url)s", "-O", "%(http_headers)j"]);
    if use_login {
        if let Some(p) = crate::auth::cookie_file() {
            c.arg("--cookies").arg(p);
        } else if !cookies_browser.is_empty() {
            c.args(["--cookies-from-browser", cookies_browser]);
        }
    }
    c.arg(format!("https://music.youtube.com/watch?v={id}"));
    let old = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![util::exe_dir()];
    paths.extend(util::extra_bin_dirs());
    paths.extend(std::env::split_paths(&old));
    if let Ok(p) = std::env::join_paths(paths) {
        c.env("PATH", p); // finds deno next to us
    }
    util::no_window(&mut c);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let t0 = Instant::now();
    let mut child = c.spawn().map_err(|e| format!("cannot start yt-dlp: {e} (run setup.ps1)"))?;
    let (mut so, mut se) = (child.stdout.take().ok_or("no stdout")?, child.stderr.take().ok_or("no stderr")?);
    let (tx, rx) = std::sync::mpsc::channel();
    let tx2 = tx.clone();
    std::thread::spawn(move || {
        let mut b = String::new();
        let _ = (&mut so).take(1 << 20).read_to_string(&mut b);
        let _ = tx.send((true, b));
    });
    std::thread::spawn(move || {
        let mut b = String::new();
        let _ = (&mut se).take(1 << 20).read_to_string(&mut b);
        let _ = tx2.send((false, b));
    });
    let deadline = Instant::now() + Duration::from_secs(TIMEOUT_SECS);
    let (mut out, mut err, mut got) = (String::new(), String::new(), 0);
    while got < 2 {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok((is_out, s)) => {
                got += 1;
                if is_out { out = s } else { err = s }
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("yt-dlp timed out after {TIMEOUT_SECS}s"));
            }
        }
    }
    let _ = child.wait();
    log(format!("resolve {id}: {:.1}s cookies={use_login}", t0.elapsed().as_secs_f32()));
    let mut lines = out.lines();
    let url = lines.next().unwrap_or("").trim().to_string();
    if !url.starts_with("http") {
        return Err(short_error(&err));
    }
    let ua = lines
        .next()
        .and_then(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .and_then(|v| v["User-Agent"].as_str().map(str::to_string))
        .unwrap_or_default();
    Ok(Resolved { expires: expire_of(&url), user_agent: if ua.len() < 400 && ua.is_ascii() && !ua.contains(['\n', '\r']) { ua } else { String::new() }, url })
}

fn expire_of(url: &str) -> u64 {
    url.split(['?', '&'])
        .find_map(|kv| kv.strip_prefix("expire=")?.parse().ok())
        .unwrap_or_else(|| now_secs() + 1800)
}

/// Last `ERROR:` line of yt-dlp's stderr, shortened for the UI.
fn short_error(err: &str) -> String {
    let l = err.lines().rev().find(|l| l.contains("ERROR")).or_else(|| err.lines().last()).unwrap_or("yt-dlp returned nothing");
    let l = l.trim().trim_start_matches("ERROR:").trim();
    let l = l.split_once("] ").map(|(_, r)| r).unwrap_or(l); // drop "[youtube] id:"
    let l = if l.contains("Sign in to confirm") { "YouTube wants a sign-in (bot check) - sign in on the Account tab".to_string() } else { l.to_string() };
    l.chars().take(140).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expire_parse() {
        assert_eq!(expire_of("https://x/videoplayback?a=1&expire=1796845792&ei=z"), 1796845792);
    }
    #[test]
    fn errors_are_short() {
        let e = "WARNING: x\nERROR: [youtube] abc: Sign in to confirm you're not a bot\n";
        assert!(short_error(e).contains("bot check"));
        assert_eq!(short_error("ERROR: [youtube] abc: Video unavailable"), "abc: Video unavailable");
    }
}

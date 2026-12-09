//! YouTube login via cookies. The cookie file never leaves this machine and is never returned by any API.
//! Used for: InnerTube calls (library, liked songs), mpv/yt-dlp (age-restricted / Premium streams).
use crate::util::{self, find_bin, lock, run_capture};
use sha1::{Digest, Sha1};
use std::{fs, path::PathBuf, process::Command, sync::{Arc, Mutex}};

pub struct Cookies {
    header: String,
    sapisid: String,
}

static CUR: Mutex<Option<Arc<Cookies>>> = Mutex::new(None);

pub fn path() -> PathBuf {
    util::config_dir().join("cookies.txt")
}

pub fn init() {
    if let Ok(t) = fs::read_to_string(path()) {
        match parse_netscape(&t) {
            Ok(c) => *lock(&CUR) = Some(Arc::new(c)),
            Err(e) => util::log(format!("stored cookies unusable: {e}")),
        }
    }
}

pub fn signed_in() -> bool {
    lock(&CUR).is_some()
}

/// Path of the cookie file iff signed in (for mpv / yt-dlp).
pub fn cookie_file() -> Option<PathBuf> {
    signed_in().then(path)
}

/// (Cookie header, Authorization header) for an origin such as https://music.youtube.com
pub fn headers(origin: &str) -> Option<(String, String)> {
    let c = lock(&CUR).clone()?;
    let ts = util::now_secs();
    let mut h = Sha1::new();
    h.update(format!("{ts} {} {origin}", c.sapisid).as_bytes());
    Some((c.header.clone(), format!("SAPISIDHASH {ts}_{}", util::hex(&h.finalize()))))
}

pub fn parse_netscape(text: &str) -> Result<Cookies, String> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let (mut sapisid, mut sapisid3) = (None, None);
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 {
            continue;
        }
        let dom = f[0].trim_start_matches('.');
        if !(dom.ends_with("youtube.com") || dom.ends_with("google.com")) {
            continue;
        }
        let (name, val) = (f[5], f[6]);
        // header-injection guard: cookie values never legitimately contain these
        if name.contains(['\r', '\n', ';', ' ']) || val.contains(['\r', '\n', ';']) {
            continue;
        }
        if name == "SAPISID" {
            sapisid = Some(val.to_string());
        }
        if name == "__Secure-3PAPISID" {
            sapisid3 = Some(val.to_string());
        }
        pairs.retain(|(n, _)| n != name);
        pairs.push((name.to_string(), val.to_string()));
    }
    let sapisid = sapisid.or(sapisid3).ok_or("No YouTube login cookies found (SAPISID missing). Sign in at music.youtube.com first.")?;
    let header = pairs.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ");
    Ok(Cookies { header, sapisid })
}

fn store(text: &str) -> Result<(), String> {
    let c = parse_netscape(text)?;
    let p = path();
    let tmp = p.with_extension("tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::io::Write;
        let mut f = fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
        f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    fs::write(&tmp, text).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
    *lock(&CUR) = Some(Arc::new(c));
    Ok(())
}

pub fn import_text(text: &str) -> Result<(), String> {
    if text.len() > 512 * 1024 {
        return Err("cookie file too large".into());
    }
    store(text)
}

/// Let yt-dlp read the cookies of a locally installed browser and save them in our own file.
pub fn import_from_browser(browser: &str) -> Result<(), String> {
    if browser.is_empty() || browser.len() > 20 || !browser.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("bad browser name".into());
    }
    let tmp = util::config_dir().join("cookies-export.tmp");
    let _ = fs::remove_file(&tmp);
    let mut c = Command::new(find_bin("yt-dlp"));
    c.args(["--cookies-from-browser", browser, "--cookies"]).arg(&tmp);
    c.args(["--simulate", "--quiet", "--no-warnings", "--no-playlist", "https://www.youtube.com/watch?v=jNQXAC9IVRw"]);
    let _ = run_capture(c, 90); // exit code is irrelevant; the cookie jar is written at exit
    let text = fs::read_to_string(&tmp).map_err(|_| format!("Could not read cookies from {browser}. Is it installed, and are you signed in there? (Chrome/Edge often lock their cookie store: try Firefox or paste cookies.txt.)"));
    let _ = fs::remove_file(&tmp);
    store(&text?)
}

pub fn logout() {
    *lock(&CUR) = None;
    let _ = fs::remove_file(path());
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# Netscape HTTP Cookie File\n\
.youtube.com\tTRUE\t/\tTRUE\t1999999999\tSAPISID\tabc123\n\
#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1999999999\tSID\tsidval\n\
.google.com\tTRUE\t/\tTRUE\t1999999999\t__Secure-3PAPISID\tabc123\n\
.example.com\tTRUE\t/\tTRUE\t1999999999\tNOPE\tx\n\
.youtube.com\tTRUE\t/\tTRUE\t1999999999\tbad\tva\r\nlue\n";

    #[test]
    fn parses_and_filters() {
        let c = parse_netscape(SAMPLE).unwrap();
        assert!(c.header.contains("SAPISID=abc123") && c.header.contains("SID=sidval"));
        assert!(!c.header.contains("NOPE"));
        assert_eq!(c.sapisid, "abc123");
    }

    #[cfg(unix)]
    #[test]
    fn stored_cookie_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("ytmlite-test-{}", std::process::id()));
        std::env::set_var("XDG_CONFIG_HOME", &d);
        import_text(SAMPLE).unwrap();
        let mode = fs::metadata(path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "cookie file must be owner-only");
        logout();
        assert!(!path().exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn rejects_logged_out_cookies() {
        let t = ".youtube.com\tTRUE\t/\tTRUE\t1999999999\tVISITOR_INFO1_LIVE\tx\n";
        assert!(parse_netscape(t).is_err());
    }

    #[test]
    fn sapisidhash_shape() {
        *lock(&CUR) = Some(Arc::new(parse_netscape(SAMPLE).unwrap()));
        let (cookie, auth) = headers("https://music.youtube.com").unwrap();
        assert!(cookie.contains("SAPISID=") && auth.starts_with("SAPISIDHASH ") && auth.split('_').last().unwrap().len() == 40);
        *lock(&CUR) = None;
    }
}

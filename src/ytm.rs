//! YouTube Music metadata: search + radio via the public InnerTube web endpoints,
//! with a yt-dlp search fallback. Audio itself is resolved by mpv+yt-dlp.
use crate::util::{find_bin, run_capture, now_secs};
use serde_json::{json, Value};
use std::{process::Command, sync::OnceLock, time::Duration};

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub thumb: String,
    pub dur: u32,
}

impl Track {
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "t": self.title, "a": self.artist, "i": self.thumb, "d": self.dur})
    }

    /// Validates untrusted input: the id is interpolated into a URL handed to mpv/yt-dlp,
    /// so only plain video-id characters are accepted.
    pub fn from_json(v: &Value) -> Option<Track> {
        let id = v["id"].as_str()?;
        if !valid_id(id) {
            return None;
        }
        let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
        let thumb = v["i"].as_str().unwrap_or("");
        Some(Track {
            id: id.to_string(),
            title: cut(v["t"].as_str().unwrap_or("Unknown"), 200),
            artist: cut(v["a"].as_str().unwrap_or(""), 200),
            thumb: if thumb.starts_with("https://") && thumb.len() < 400 { thumb.to_string() } else { String::new() },
            dur: v["d"].as_u64().unwrap_or(0).min(86_400) as u32,
        })
    }
}

pub fn valid_id(id: &str) -> bool {
    (6..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Browser to read YouTube cookies from (e.g. "firefox", "edge"); empty = none.
pub static COOKIES: OnceLock<String> = OnceLock::new();

fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        let mut b = ureq::AgentBuilder::new();
        for var in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
            if let Some(p) = std::env::var(var).ok().and_then(|u| ureq::Proxy::new(u).ok()) {
                b = b.proxy(p);
                break;
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        let b = match native_tls::TlsConnector::new() {
            Ok(c) => b.tls_connector(std::sync::Arc::new(c)),
            Err(_) => b,
        };
        b.timeout_connect(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:128.0) Gecko/20100101 Firefox/128.0")
            .build()
    })
}

/// "1.YYYYMMDD.01.00" like the real web client.
fn client_version() -> String {
    let days = (now_secs() / 86_400) as i64;
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("1.{y:04}{m:02}{d:02}.01.00")
}

fn innertube(endpoint: &str, mut body: Value) -> Result<Value, String> {
    body["context"] = json!({"client": {
        "clientName": "WEB_REMIX", "clientVersion": client_version(), "hl": "en", "gl": "US"
    }});
    let url = format!(
        "https://music.youtube.com/youtubei/v1/{endpoint}?prettyPrint=false&key=AIzaSyC9XL3ZjWddXya6X74dJoCTL-WEYFDNX30"
    );
    let mut req = agent()
        .post(&url)
        .set("Origin", "https://music.youtube.com")
        .set("Referer", "https://music.youtube.com/")
        .set("Content-Type", "application/json");
    if let Some((cookie, authz)) = crate::auth::headers("https://music.youtube.com") {
        req = req.set("Cookie", &cookie).set("Authorization", &authz).set("X-Goog-AuthUser", "0").set("X-Origin", "https://music.youtube.com");
    }
    let text = req
        .send_string(&body.to_string())
        .map_err(|e| e.to_string())?
        .into_string()
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

pub fn search(q: &str) -> Result<Vec<Track>, String> {
    let q: String = q.chars().take(200).collect();
    match innertube_search(&q) {
        Ok(t) if !t.is_empty() => return Ok(t),
        Ok(_) => crate::util::log("innertube search: no results parsed, falling back to yt-dlp"),
        Err(e) => crate::util::log(format!("innertube search failed: {e}; falling back to yt-dlp")),
    }
    ytdlp_search(&q)
}

/// Plain search first; if the server offers a "Songs" filter chip, use the exact params
/// it gives us (hard-coded filter values go stale and then silently return nothing).
fn innertube_search(q: &str) -> Result<Vec<Track>, String> {
    let first = innertube("search", json!({"query": q}))?;
    // prefer real songs; if this region/session has no Songs filter, use Videos
    if let Some(p) = chip_params(&first, "Songs").or_else(|| chip_params(&first, "Videos")) {
        if let Ok(v) = innertube("search", json!({"query": q, "params": p})) {
            let t = parse_search(&v);
            if !t.is_empty() {
                return Ok(t);
            }
        }
    }
    Ok(parse_search(&first))
}

fn chip_params(v: &Value, label: &str) -> Option<String> {
    let mut chips = Vec::new();
    collect(v, "chipCloudChipRenderer", &mut chips);
    chips
        .into_iter()
        .find(|c| runs_text(&c["text"]) == label)
        .and_then(|c| c["navigationEndpoint"]["searchEndpoint"]["params"].as_str().map(String::from))
}

pub fn radio(video_id: &str) -> Result<Vec<Track>, String> {
    if !valid_id(video_id) {
        return Err("bad id".into());
    }
    let v = innertube(
        "next",
        json!({"videoId": video_id, "playlistId": format!("RDAMVM{video_id}"), "isAudioOnly": true}),
    )?;
    Ok(parse_radio(&v).into_iter().filter(|t| t.id != video_id).collect())
}

fn ytdlp_search(q: &str) -> Result<Vec<Track>, String> {
    let mut c = Command::new(find_bin("yt-dlp"));
    if let Some(f) = crate::auth::cookie_file() {
        c.arg("--cookies").arg(f);
    } else if let Some(b) = COOKIES.get().filter(|b| !b.is_empty()) {
        c.args(["--cookies-from-browser", b]);
    }
    c.args(["--flat-playlist", "--dump-json", "--no-warnings", "--skip-download"])
        .arg(format!("ytsearch15:{q}"));
    let out = run_capture(c, 30)?;
    let mut v = Vec::new();
    for line in out.lines() {
        let Ok(j) = serde_json::from_str::<Value>(line) else { continue };
        let Some(id) = j["id"].as_str().filter(|i| valid_id(i)) else { continue };
        v.push(Track {
            id: id.into(),
            title: j["title"].as_str().unwrap_or("Unknown").into(),
            artist: j["uploader"].as_str().or(j["channel"].as_str()).unwrap_or("").trim_end_matches(" - Topic").into(),
            thumb: format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg"),
            dur: j["duration"].as_f64().unwrap_or(0.0) as u32,
        });
    }
    if v.is_empty() { Err("no results".into()) } else { Ok(v) }
}


// ---------------------------------------------------------------- playlists / library

#[derive(Clone, Debug, PartialEq)]
pub struct ListRef {
    pub id: String,
    pub title: String,
    pub sub: String,
}

/// Accepts a playlist URL (…?list=PL…) or a bare id. "LM" = Liked songs.
pub fn extract_playlist_id(input: &str) -> Option<String> {
    let s = input.trim();
    let raw = match s.find("list=") {
        Some(i) => s[i + 5..].split(['&', '#']).next().unwrap_or(""),
        None => s,
    };
    let raw = raw.strip_prefix("VL").filter(|r| r.len() > 2).unwrap_or(raw);
    ((2..=64).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then(|| raw.to_string())
}

pub fn is_logged_in(v: &Value) -> bool {
    let mut p = Vec::new();
    collect(v, "serviceTrackingParams", &mut p);
    let mut flag = None;
    for sp in p.iter().filter_map(|x| x.as_array()).flatten() {
        if sp["service"] == "GFEEDBACK" {
            for kv in sp["params"].as_array().into_iter().flatten() {
                if kv["key"] == "logged_in" {
                    flag = kv["value"].as_str().map(|s| s == "1");
                }
            }
        }
    }
    flag.unwrap_or(false)
}

fn playlist_title(v: &Value) -> String {
    for key in ["musicResponsiveHeaderRenderer", "musicDetailHeaderRenderer", "musicEditablePlaylistDetailHeaderRenderer"] {
        let mut h = Vec::new();
        collect(v, key, &mut h);
        for x in h {
            let t = runs_text(&x["title"]);
            if !t.is_empty() {
                return t;
            }
        }
    }
    "Playlist".into()
}

pub fn parse_playlist_items(v: &Value) -> Vec<Track> {
    let mut shelves = Vec::new();
    collect(v, "musicPlaylistShelfRenderer", &mut shelves);
    let mut items = Vec::new();
    if shelves.is_empty() {
        collect(v, "musicResponsiveListItemRenderer", &mut items);
    } else {
        for s in shelves {
            collect(s, "musicResponsiveListItemRenderer", &mut items);
        }
    }
    let mut out = Vec::new();
    for r in items {
        if r["musicItemRendererDisplayPolicy"] == "MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT" {
            continue; // deleted / unavailable
        }
        let Some(id) = r["playlistItemData"]["videoId"].as_str().filter(|i| valid_id(i)) else { continue };
        let col = |i: usize| runs_text(&r["flexColumns"][i]["musicResponsiveListItemFlexColumnRenderer"]["text"]);
        let title = col(0);
        if title.is_empty() {
            continue;
        }
        let dur = r["fixedColumns"][0]["musicResponsiveListItemFixedColumnRenderer"]["text"]["runs"][0]["text"].as_str().and_then(parse_duration).unwrap_or(0);
        out.push(Track { id: id.into(), title, artist: col(1), thumb: last_thumb(&r["thumbnail"]), dur });
    }
    out
}

fn continuation_token(v: &Value) -> Option<String> {
    let mut c = Vec::new();
    collect(v, "continuationCommand", &mut c);
    if let Some(t) = c.first().and_then(|c| c["token"].as_str()) {
        return Some(t.to_string());
    }
    let mut n = Vec::new();
    collect(v, "nextContinuationData", &mut n);
    n.first().and_then(|c| c["continuation"].as_str()).map(String::from)
}

/// (title, tracks) of a playlist; follows continuations up to ~500 tracks.
pub fn playlist(id: &str) -> Result<(String, Vec<Track>), String> {
    let first = innertube("browse", json!({"browseId": format!("VL{id}")}))?;
    let title = if id == "LM" { "Liked songs".to_string() } else { playlist_title(&first) };
    let mut tracks = parse_playlist_items(&first);
    let mut tok = continuation_token(&first);
    for _ in 0..4 {
        let Some(t) = tok.take() else { break };
        let Ok(next) = innertube("browse", json!({"continuation": t})) else { break };
        let more = parse_playlist_items(&next);
        if more.is_empty() {
            break;
        }
        tracks.extend(more);
        tok = continuation_token(&next);
    }
    if tracks.is_empty() {
        return Err(if !is_logged_in(&first) && (id == "LM" || id.starts_with("RDPN")) {
            "This playlist needs a signed-in account.".into()
        } else {
            "Playlist is empty, private, or could not be read.".into()
        });
    }
    Ok((title, crate::store::dedupe(tracks)))
}

pub fn parse_library(v: &Value) -> Vec<ListRef> {
    let mut items = Vec::new();
    collect(v, "musicTwoRowItemRenderer", &mut items);
    items
        .into_iter()
        .filter_map(|r| {
            let b = r["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str()?;
            let id = b.strip_prefix("VL")?;
            let id = extract_playlist_id(id)?;
            Some(ListRef { id, title: runs_text(&r["title"]), sub: runs_text(&r["subtitle"]) })
        })
        .collect()
}

/// The signed-in user's playlists (plus "Liked songs"). Errors if the session is not valid.
pub fn library() -> Result<Vec<ListRef>, String> {
    if !crate::auth::signed_in() {
        return Err("Sign in first (Account tab).".into());
    }
    let v = innertube("browse", json!({"browseId": "FEmusic_liked_playlists"}))?;
    if !is_logged_in(&v) {
        return Err("Session expired or cookies invalid. Sign in again (Account tab).".into());
    }
    let mut out = vec![ListRef { id: "LM".into(), title: "Liked songs".into(), sub: "Auto playlist".into() }];
    out.extend(parse_library(&v).into_iter().filter(|l| l.id != "LM"));
    Ok(out)
}

// ---------- JSON helpers ----------

fn collect<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k == key { out.push(x) } else { collect(x, key, out) }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect(x, key, out)),
        _ => {}
    }
}

fn runs_text(v: &Value) -> String {
    v["runs"].as_array().map(|r| r.iter().filter_map(|x| x["text"].as_str()).collect::<String>()).unwrap_or_default()
}

fn last_thumb(v: &Value) -> String {
    let mut f = Vec::new();
    collect(v, "thumbnails", &mut f);
    f.first()
        .and_then(|a| a.as_array())
        .and_then(|a| a.last())
        .and_then(|t| t["url"].as_str())
        .unwrap_or("")
        .to_string()
}

pub fn parse_duration(s: &str) -> Option<u32> {
    let mut total = 0u32;
    let mut n = 0;
    for p in s.trim().split(':') {
        total = total * 60 + p.parse::<u32>().ok()?;
        n += 1;
    }
    (1..=3).contains(&n).then_some(total)
}

pub fn parse_search(v: &Value) -> Vec<Track> {
    let mut items = Vec::new();
    collect(v, "musicResponsiveListItemRenderer", &mut items);
    let mut out = Vec::new();
    for r in items {
        let Some(id) = r["playlistItemData"]["videoId"].as_str().filter(|i| valid_id(i)) else { continue };
        let col = |i: usize| &r["flexColumns"][i]["musicResponsiveListItemFlexColumnRenderer"]["text"];
        let title = runs_text(col(0));
        if title.is_empty() {
            continue;
        }
        let sub = runs_text(col(1));
        let parts: Vec<&str> = sub.split(" \u{2022} ").collect();
        if parts[0] == "Episode" || parts[0] == "Podcast" {
            continue;
        }
        let mut dur = 0;
        let mut artist = "";
        for (i, p) in parts.iter().enumerate() {
            if let Some(d) = parse_duration(p).filter(|_| i > 0) {
                dur = d;
            } else if artist.is_empty() && !matches!(*p, "Song" | "Video") {
                artist = p;
            }
        }
        out.push(Track { id: id.into(), title, artist: artist.into(), thumb: last_thumb(&r["thumbnail"]), dur });
    }
    out
}

pub fn parse_radio(v: &Value) -> Vec<Track> {
    let mut items = Vec::new();
    collect(v, "playlistPanelVideoRenderer", &mut items);
    let mut out = Vec::new();
    for r in items {
        let Some(id) = r["videoId"].as_str().filter(|i| valid_id(i)) else { continue };
        let by = runs_text(&r["longBylineText"]);
        out.push(Track {
            id: id.into(),
            title: runs_text(&r["title"]),
            artist: by.split(" \u{2022} ").next().unwrap_or("").into(),
            thumb: last_thumb(&r["thumbnail"]),
            dur: parse_duration(&runs_text(&r["lengthText"])).unwrap_or(0),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert!(valid_id("dQw4w9WgXcQ"));
        assert!(!valid_id("x&y=z"));
        assert!(!valid_id("https://evil"));
        assert!(!valid_id("short"));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("3:45"), Some(225));
        assert_eq!(parse_duration("1:02:03"), Some(3723));
        assert_eq!(parse_duration("Artist"), None);
    }

    #[test]
    fn client_ver_shape() {
        let v = client_version();
        assert!(v.starts_with("1.20") && v.ends_with(".01.00") && v.len() == 16, "{v}");
    }

    #[test]
    fn search_shape() {
        let v = json!({"contents":{"x":[{"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"dQw4w9WgXcQ"},
            "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{"url":"https://a/s"},{"url":"https://a/l"}]}}},
            "flexColumns":[
              {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Never Gonna Give You Up"}]}}},
              {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Song"},{"text":" \u{2022} "},{"text":"Rick Astley"},{"text":" \u{2022} "},{"text":"Album"},{"text":" \u{2022} "},{"text":"3:33"}]}}}]
        }},{"musicResponsiveListItemRenderer":{"flexColumns":[]}}]}});
        let t = parse_search(&v);
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].artist.as_str(), t[0].dur, t[0].thumb.as_str()), ("Rick Astley", 213, "https://a/l"));
    }

    #[test]
    fn radio_shape() {
        let v = json!({"a":[{"playlistPanelVideoRenderer":{"videoId":"abcdefghijk",
            "title":{"runs":[{"text":"T"}]},"longBylineText":{"runs":[{"text":"Art"},{"text":" \u{2022} "},{"text":"Alb"}]},
            "lengthText":{"runs":[{"text":"2:00"}]},"thumbnail":{"thumbnails":[{"url":"https://x/y"}]}}}]});
        let t = parse_radio(&v);
        assert_eq!((t[0].artist.as_str(), t[0].dur), ("Art", 120));
    }

    #[test]
    fn playlist_ids() {
        assert_eq!(extract_playlist_id("https://music.youtube.com/playlist?list=PLabc_123-xyz&si=q").as_deref(), Some("PLabc_123-xyz"));
        assert_eq!(extract_playlist_id("VLPLabc123").as_deref(), Some("PLabc123"));
        assert_eq!(extract_playlist_id("LM").as_deref(), Some("LM"));
        assert!(extract_playlist_id("PL;rm -rf").is_none());
        assert!(extract_playlist_id("").is_none());
    }

    #[test]
    fn playlist_items_and_continuation() {
        let item = |vid: &str, grey: bool| json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId": vid},
            "musicItemRendererDisplayPolicy": if grey {"MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT"} else {"x"},
            "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Song "},{"text": vid}]}}},
                           {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"A"},{"text":", "},{"text":"B"}]}}}],
            "fixedColumns":[{"musicResponsiveListItemFixedColumnRenderer":{"text":{"runs":[{"text":"4:05"}]}}}]}});
        let v = json!({"x":{"musicPlaylistShelfRenderer":{"contents":[item("aaaaaaaaaaa", false), item("bbbbbbbbbbb", true), item("ccccccccccc", false)]}},
                       "other":{"musicResponsiveListItemRenderer":{"playlistItemData":{"videoId":"zzzzzzzzzzz"}}},
                       "c":{"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"TOK"}}}}});
        let t = parse_playlist_items(&v);
        assert_eq!(t.len(), 2); // grey-out and out-of-shelf items skipped
        assert_eq!((t[0].artist.as_str(), t[0].dur), ("A, B", 245));
        assert_eq!(continuation_token(&v).as_deref(), Some("TOK"));
    }

    #[test]
    fn library_and_login_flag() {
        let v = json!({"responseContext":{"serviceTrackingParams":[{"service":"GFEEDBACK","params":[{"key":"logged_in","value":"1"}]}]},
            "g":[{"musicTwoRowItemRenderer":{"title":{"runs":[{"text":"Gym"}]},"subtitle":{"runs":[{"text":"Playlist"}]},
                  "navigationEndpoint":{"browseEndpoint":{"browseId":"VLPL12345678"}}}},
                 {"musicTwoRowItemRenderer":{"title":{"runs":[{"text":"New playlist"}]},"navigationEndpoint":{"createPlaylistEndpoint":{}}}}]});
        assert!(is_logged_in(&v));
        let l = parse_library(&v);
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].id.as_str(), l[0].title.as_str()), ("PL12345678", "Gym"));
        assert!(!is_logged_in(&json!({})));
    }

    #[test]
    fn from_json_rejects_injection() {
        assert!(Track::from_json(&json!({"id": "--exec=calc"})).is_none());
        assert!(Track::from_json(&json!({"id": "dQw4w9WgXcQ", "i": "file:///etc/passwd"})).unwrap().thumb.is_empty());
    }
}

#[cfg(test)]
mod live_fixture {
    use super::*;
    #[test]
    fn real_responses() {
        let (Ok(s), Ok(n)) = (std::env::var("FIX_SEARCH"), std::env::var("FIX_NEXT")) else { return };
        let s: Value = serde_json::from_str(&std::fs::read_to_string(s).unwrap()).unwrap();
        let n: Value = serde_json::from_str(&std::fs::read_to_string(n).unwrap()).unwrap();
        let (a, b) = (parse_search(&s), parse_radio(&n));
        for t in a.iter().take(5) { eprintln!("S {t:?}"); }
        for t in b.iter().take(3) { eprintln!("R {t:?}"); }
        assert!(!a.is_empty() && !b.is_empty());
    }
}

#[cfg(test)]
mod live_playlist {
    use super::*;
    #[test]
    fn real_playlist() {
        let Ok(p) = std::env::var("FIX_PLAYLIST") else { return };
        let v: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        let t = parse_playlist_items(&v);
        eprintln!("TITLE={} COUNT={} CONT={:?} LOGGED_IN={}", playlist_title(&v), t.len(), continuation_token(&v).map(|s| s.len()), is_logged_in(&v));
        for x in t.iter().take(3) { eprintln!("T {:?}", (&x.id, &x.title, &x.artist, x.dur)); }
        assert!(!t.is_empty());
    }
}

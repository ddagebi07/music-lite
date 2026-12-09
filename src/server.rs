use crate::{config::Config, player::Player, util::{ct_eq, lock, log}, ytm};
use serde_json::{json, Value};
use std::{
    io::Read,
    net::{IpAddr, UdpSocket},
    sync::{atomic::{AtomicU16, Ordering::SeqCst}, Arc, Mutex},
};
use tiny_http::{Header, Method, Request, Response, Server};

pub struct App {
    pub cfg: Mutex<Config>,
    pub player: Arc<Player>,
    pub port: AtomicU16,
    pub store: crate::store::Store,
    /// recently opened YouTube playlists: (id, title, tracks)
    pub yt_cache: Mutex<Vec<(String, String, Vec<ytm::Track>)>>,
}

const INDEX: &str = include_str!("web.html");

fn hdr(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).expect("static header")
}

pub fn lan_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?; // UDP connect sends nothing; it only selects a route
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

pub fn remote_url(app: &App, host: &str) -> String {
    format!("http://{host}:{}/#t={}", app.port.load(SeqCst), lock(&app.cfg).token)
}

/// QR code as (width, row-major dark modules) for the native pairing screen.
pub fn qr_modules(text: &str) -> Option<(usize, Vec<bool>)> {
    let q = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let w = q.width();
    Some((w, q.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect()))
}

/// The phone address must never move: the port is the configured one and nothing else. If it is
/// still taken (e.g. the previous instance is exiting), keep retrying in the background instead of
/// silently picking another port, which would break every paired phone.
pub fn spawn(app: Arc<App>) -> Result<(), String> {
    let port = lock(&app.cfg).port;
    app.port.store(port, SeqCst);
    std::thread::Builder::new()
        .name("http-bind".into())
        .spawn(move || {
            let mut warned = false;
            let server = loop {
                match Server::http(("0.0.0.0", port)) {
                    Ok(s) => break Arc::new(s),
                    Err(e) => {
                        if !warned {
                            log(format!("remote server: port {port} busy ({e}); retrying until it is free"));
                            warned = true;
                        }
                        std::thread::sleep(std::time::Duration::from_secs(3));
                    }
                }
            };
            log(format!("remote server on port {port}"));
            for n in 0..4 {
                let (srv, app) = (server.clone(), app.clone());
                std::thread::Builder::new()
                    .name(format!("http-{n}"))
                    .spawn(move || {
                        for rq in srv.incoming_requests() {
                            let app = app.clone();
                            // a panic in one request must never take the worker (or the app) down
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || handle(&app, rq)));
                        }
                    })
                    .ok();
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// This PC's name as the phone can use it instead of an IP (survives DHCP changes).
pub fn host_name() -> Option<String> {
    let n = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            let o = std::process::Command::new("hostname").output().ok()?;
            String::from_utf8(o.stdout).ok()
        })?;
    let n = n.trim().trim_end_matches(".local").to_string();
    (!n.is_empty() && n.len() < 64 && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')).then_some(n)
}

fn host_ok(host: &str) -> bool {
    // Only IP literals, localhost, mDNS names and single-label LAN names (this PC's name): a public
    // domain always has a dot, so this still blocks DNS-rebinding attacks from web pages.
    let h = if host.starts_with('[') { host.split(']').next().unwrap_or("") } else { host.split(':').next().unwrap_or("") };
    h == "localhost" || h.ends_with(".local") || (!h.is_empty() && !h.contains('.') && h.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')) || h.starts_with('[') || h.parse::<std::net::Ipv4Addr>().is_ok()
}

fn json_resp(code: u16, v: Value) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(v.to_string())
        .with_status_code(code)
        .with_header(hdr("Content-Type", "application/json"))
        .with_header(hdr("Cache-Control", "no-store"))
}

fn html_resp(body: String) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(body)
        .with_header(hdr("Content-Type", "text/html; charset=utf-8"))
        .with_header(hdr("Cache-Control", "no-store"))
        .with_header(hdr("X-Content-Type-Options", "nosniff"))
        .with_header(hdr("Referrer-Policy", "no-referrer"))
        .with_header(hdr(
            "Content-Security-Policy",
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src https: data:; connect-src 'self'",
        ))
}

fn handle(app: &Arc<App>, mut rq: Request) {
    let host = rq.headers().iter().find(|h| h.field.equiv("Host")).map(|h| h.value.to_string()).unwrap_or_default();
    let is_local = rq.remote_addr().map(|a| a.ip().is_loopback()).unwrap_or(false);
    let method = rq.method().clone();
    let url = rq.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));

    if !host_ok(&host) {
        let _ = rq.respond(json_resp(421, json!({"error": "bad host"})));
        return;
    }
    let token = lock(&app.cfg).token.clone();

    let resp = match (&method, path) {
        (Method::Get, "/") => html_resp(INDEX.to_string()),
        (Method::Get, "/icon.svg") => Response::from_string(ICON)
            .with_header(hdr("Content-Type", "image/svg+xml"))
            .with_header(hdr("Cache-Control", "max-age=86400")),
        // The manifest embeds the token in start_url so an installed home-screen app (which has its own
        // storage on iOS) stays paired. It is only served to someone who already knows the token.
        (Method::Get, "/manifest.webmanifest") => {
            let t = query.split('&').find_map(|kv| kv.strip_prefix("t=")).unwrap_or("");
            if !ct_eq(t, &token) {
                json_resp(401, json!({"error": "unauthorized"}))
            } else {
                Response::from_string(
                    json!({"name": "YTM Lite remote", "short_name": "YTM Lite", "start_url": format!("/#t={token}"),
                           "display": "standalone", "background_color": "#0e0e11", "theme_color": "#0e0e11",
                           "icons": [{"src": "/icon.svg", "sizes": "any", "type": "image/svg+xml", "purpose": "any"}]})
                    .to_string(),
                )
                .with_header(hdr("Content-Type", "application/manifest+json"))
                .with_header(hdr("Cache-Control", "no-store"))
            }
        }
        (_, p) if p.starts_with("/api/") => {
            let tok = rq.headers().iter().find(|h| h.field.equiv("X-Token")).map(|h| h.value.to_string()).unwrap_or_default();
            if !ct_eq(&tok, &token) {
                json_resp(401, json!({"error": "unauthorized"}))
            } else {
                let mut body = String::new();
                if method == Method::Post {
                    let _ = rq.as_reader().take(256 * 1024).read_to_string(&mut body);
                }
                api(app, &method, p, query, &body, is_local)
            }
        }
        _ => json_resp(404, json!({"error": "not found"})),
    };
    let _ = rq.respond(resp);
}

type Resp = Response<std::io::Cursor<Vec<u8>>>;

fn err(code: u16, e: impl ToString) -> Resp {
    json_resp(code, json!({"error": e.to_string()}))
}

fn tracks_json(t: &[ytm::Track]) -> Value {
    Value::Array(t.iter().map(|t| t.to_json()).collect())
}

fn parse_tracks(b: &Value) -> Vec<ytm::Track> {
    if let Some(a) = b["tracks"].as_array() {
        a.iter().filter_map(ytm::Track::from_json).collect()
    } else {
        ytm::Track::from_json(&b["track"]).into_iter().collect()
    }
}

fn api(app: &Arc<App>, method: &Method, path: &str, query: &str, body: &str, is_local: bool) -> Resp {
    let b: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let pl = &app.player;
    let ok = || json_resp(200, json!({"ok": true}));
    let seg: Vec<&str> = path.trim_start_matches("/api/").split('/').collect();
    let start = b["start"].as_u64().unwrap_or(0) as usize;
    let shuffle = b["shuffle"].as_bool().unwrap_or(false);

    match (method, seg.as_slice()) {
        (Method::Get, ["state"]) => {
            let qv = query.split('&').find_map(|kv| kv.strip_prefix("qv=")).and_then(|v| v.parse().ok());
            let mut s = pl.snapshot(qv);
            s["signed_in"] = json!(app.signed_in());
            json_resp(200, s)
        }
        (Method::Post, ["search"]) => match app.search(b["q"].as_str().unwrap_or("")) {
            Ok(t) => json_resp(200, json!({"results": tracks_json(&t)})),
            Err(e) => err(502, e),
        },
        (Method::Post, ["play"]) => {
            let tracks = parse_tracks(&b);
            if tracks.is_empty() {
                return err(400, "no valid tracks");
            }
            pl.play_tracks(tracks, start);
            ok()
        }
        (Method::Post, ["enqueue"]) => {
            let t = parse_tracks(&b);
            if t.is_empty() {
                return err(400, "bad track");
            }
            app.enqueue_all(t);
            ok()
        }
        (Method::Post, ["cmd"]) => {
            let v = &b["v"];
            match b["a"].as_str().unwrap_or("") {
                "toggle" => pl.toggle(),
                "next" => pl.next(),
                "prev" => pl.prev(),
                "seek" => pl.seek(v.as_f64().unwrap_or(0.0)),
                "jump" => pl.jump(v.as_u64().unwrap_or(0) as usize),
                "remove" => pl.remove(v.as_u64().unwrap_or(u64::MAX) as usize),
                "clear" => pl.clear(),
                "volume" => app.set_volume(v.as_i64().unwrap_or(70)),
                "radio" => app.set_radio(v.as_bool().unwrap_or(true)),
                _ => return err(400, "unknown action"),
            }
            ok()
        }

        // ---- local playlists
        (Method::Get, ["playlists"]) => json_resp(200, json!({"lists": app.store.list()})),
        (Method::Post, ["playlists"]) => {
            let name = b["name"].as_str().unwrap_or("New playlist");
            let r = if b["from_queue"].as_bool().unwrap_or(false) { app.save_queue(name) } else { app.store.create(name, parse_tracks(&b)) };
            match r {
                Ok(id) => json_resp(200, json!({"id": id})),
                Err(e) => err(400, e),
            }
        }
        (Method::Get, ["playlists", id]) => match app.store.get(id) {
            Some(p) => json_resp(200, json!({"id": p.id, "name": p.name, "tracks": tracks_json(&p.tracks)})),
            None => err(404, "not found"),
        },
        (Method::Post, ["playlists", id, action]) => match *action {
            "add" => match app.store.add(id, parse_tracks(&b)) {
                Some(n) => json_resp(200, json!({"added": n})),
                None => err(404, "not found"),
            },
            "remove" => {
                if app.store.remove_at(id, b["i"].as_u64().unwrap_or(u64::MAX) as usize) { ok() } else { err(404, "not found") }
            }
            "rename" => {
                if app.store.rename(id, b["name"].as_str().unwrap_or("")) { ok() } else { err(404, "not found") }
            }
            "delete" => {
                if app.store.delete(id) { ok() } else { err(404, "not found") }
            }
            "play" => match app.play_local(id, start, shuffle) {
                Ok(n) => json_resp(200, json!({"playing": n})),
                Err(e) => err(400, e),
            },
            "enqueue" => match app.store.get(id) {
                Some(p) => {
                    app.enqueue_all(p.tracks);
                    ok()
                }
                None => err(404, "not found"),
            },
            _ => err(404, "not found"),
        },

        // ---- YouTube playlists / library
        (Method::Post, ["yt", "open"]) => match app.yt_open(b["q"].as_str().unwrap_or("")) {
            Ok((id, title, t)) => json_resp(200, json!({"id": id, "title": title, "tracks": tracks_json(&t)})),
            Err(e) => err(502, e),
        },
        (Method::Post, ["yt", "play"]) => match app.play_yt(b["id"].as_str().unwrap_or(""), start, shuffle) {
            Ok(n) => json_resp(200, json!({"playing": n})),
            Err(e) => err(502, e),
        },
        (Method::Post, ["yt", "import"]) => match app.import_yt(b["id"].as_str().unwrap_or(""), b["name"].as_str()) {
            Ok(id) => json_resp(200, json!({"id": id})),
            Err(e) => err(502, e),
        },
        (Method::Get, ["library"]) => match app.library() {
            Ok(l) => json_resp(200, json!({"lists": l.iter().map(|l| json!({"id": l.id, "title": l.title, "sub": l.sub})).collect::<Vec<_>>()})),
            Err(e) => err(401, e),
        },

        // ---- misc
        (Method::Get, ["auth"]) => json_resp(200, json!({"signed_in": app.signed_in(), "local": is_local})),
        (Method::Post, ["ui", "show"]) if is_local => {
            crate::ui::show(b["tab"].as_i64().map(|t| t as i32));
            ok()
        }
        _ => err(404, "not found"),
    }
}

const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512"><rect width="512" height="512" rx="112" fill="#0e0e11"/><circle cx="256" cy="256" r="150" fill="none" stroke="#ff3d57" stroke-width="28"/><path d="M222 190v132l108-66z" fill="#ff3d57"/></svg>"##;

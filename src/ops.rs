//! Application-level operations shared by the phone API (server.rs) and the native window (ui.rs).
//! Everything here may block (network, yt-dlp): call it from a worker thread, never from the UI thread.
use crate::{
    auth,
    server::App,
    store::dedupe,
    util::{lock, shuffle},
    ytm::{self, ListRef, Track},
};

const CACHE_MAX: usize = 8;

impl App {
    pub fn search(&self, q: &str) -> Result<Vec<Track>, String> {
        let q = q.trim();
        if q.is_empty() {
            return Err("Type something to search.".into());
        }
        // pasting a playlist link into the search box opens that playlist
        if q.contains("list=") {
            if let Some(id) = ytm::extract_playlist_id(q) {
                return self.yt_playlist(&id).map(|(_, t)| t);
            }
        }
        ytm::search(q)
    }

    /// (id, title, tracks) for a YouTube playlist URL / id (cached briefly).
    pub fn yt_open(&self, input: &str) -> Result<(String, String, Vec<Track>), String> {
        let id = ytm::extract_playlist_id(input).ok_or("That doesn't look like a playlist link or id.")?;
        let (title, tracks) = self.yt_playlist_titled(&id)?;
        Ok((id, title, tracks))
    }

    fn yt_playlist(&self, id: &str) -> Result<(String, Vec<Track>), String> {
        self.yt_playlist_titled(id)
    }

    fn yt_playlist_titled(&self, id: &str) -> Result<(String, Vec<Track>), String> {
        if let Some((_, t, v)) = lock(&self.yt_cache).iter().find(|(k, _, _)| k == id).cloned() {
            return Ok((t, v));
        }
        let (title, tracks) = ytm::playlist(id)?;
        let mut c = lock(&self.yt_cache);
        c.retain(|(k, _, _)| k != id);
        c.push((id.to_string(), title.clone(), tracks.clone()));
        if c.len() > CACHE_MAX {
            c.remove(0);
        }
        Ok((title, tracks))
    }

    pub fn play_yt(&self, id: &str, start: usize, do_shuffle: bool) -> Result<usize, String> {
        let (_, mut tracks) = self.yt_playlist_titled(id)?;
        let start = start.min(tracks.len().saturating_sub(1));
        self.start_list(&mut tracks, start, do_shuffle)
    }

    pub fn import_yt(&self, id: &str, name: Option<&str>) -> Result<String, String> {
        let (title, tracks) = self.yt_playlist_titled(id)?;
        self.store.create(name.unwrap_or(&title), tracks)
    }

    pub fn play_local(&self, id: &str, start: usize, do_shuffle: bool) -> Result<usize, String> {
        let mut tracks = self.store.get(id).ok_or("Playlist not found.")?.tracks;
        if tracks.is_empty() {
            return Err("This playlist is empty.".into());
        }
        let start = start.min(tracks.len() - 1);
        self.start_list(&mut tracks, start, do_shuffle)
    }

    fn start_list(&self, tracks: &mut Vec<Track>, start: usize, do_shuffle: bool) -> Result<usize, String> {
        if tracks.is_empty() {
            return Err("Nothing to play.".into());
        }
        let mut list = std::mem::take(tracks);
        let start = if do_shuffle {
            shuffle(&mut list);
            0
        } else {
            start
        };
        let n = list.len();
        self.player.play_tracks(list, start);
        Ok(n)
    }

    /// Queue every track of a playlist after what is already queued.
    pub fn enqueue_all(&self, tracks: Vec<Track>) {
        for t in dedupe(tracks) {
            self.player.enqueue(t);
        }
    }

    pub fn save_queue(&self, name: &str) -> Result<String, String> {
        let t = self.player.queue_tracks();
        if t.is_empty() {
            return Err("The queue is empty.".into());
        }
        self.store.create(name, t)
    }

    pub fn library(&self) -> Result<Vec<ListRef>, String> {
        ytm::library()
    }

    pub fn set_volume(&self, v: i64) {
        let n = self.player.set_volume(v);
        let mut c = lock(&self.cfg);
        if c.volume != n {
            c.volume = n;
            c.save();
        }
    }

    pub fn set_radio(&self, on: bool) {
        self.player.set_radio(on);
        let mut c = lock(&self.cfg);
        c.radio = on;
        c.save();
    }

    // ---- account ----
    pub fn signed_in(&self) -> bool {
        auth::signed_in()
    }

    /// Cheap check that the saved cookies are really accepted by YouTube Music.
    pub fn verify_login(&self) -> Result<(), String> {
        self.library().map(|_| ())
    }

    pub fn login_browser(&self, browser: &str) -> Result<(), String> {
        auth::import_from_browser(browser)?;
        self.finish_login()
    }

    pub fn login_import(&self, text: &str) -> Result<(), String> {
        auth::import_text(text)?;
        self.finish_login()
    }

    /// Cookies were stored; make sure YouTube really accepts them. Rejected cookies are removed again so the
    /// app never claims to be signed in when it is not. A network error keeps them (we just could not check).
    fn finish_login(&self) -> Result<(), String> {
        self.after_auth_change();
        match self.verify_login() {
            Ok(()) => Ok(()),
            Err(e) if e.starts_with("Session expired") => {
                self.logout();
                Err("YouTube did not accept these cookies (not signed in, or they expired). Sign in at music.youtube.com in your browser, then import again.".into())
            }
            Err(e) => Err(format!("Cookies saved, but could not be verified right now: {e}")),
        }
    }

    pub fn logout(&self) {
        auth::logout();
        self.after_auth_change();
    }

    fn after_auth_change(&self) {
        lock(&self.yt_cache).clear();
        self.player.apply_cookies();
    }
}

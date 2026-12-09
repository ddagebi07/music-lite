//! Local playlists, stored in playlists.json (atomic writes).
use crate::util::{self, lock, new_token};
use crate::ytm::Track;
use serde_json::{json, Value};
use std::sync::Mutex;

#[derive(Clone)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub tracks: Vec<Track>,
}

pub struct Store {
    items: Mutex<Vec<Playlist>>,
}

const MAX_TRACKS: usize = 2000;
const MAX_LISTS: usize = 200;

fn clean_name(n: &str) -> String {
    let n: String = n.trim().chars().filter(|c| !c.is_control()).take(80).collect();
    if n.is_empty() { "Untitled".into() } else { n }
}

impl Store {
    pub fn load() -> Store {
        let v: Value = std::fs::read_to_string(util::config_dir().join("playlists.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        let items = v["playlists"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        Some(Playlist {
                            id: p["id"].as_str().filter(|i| i.len() == 8 && i.bytes().all(|b| b.is_ascii_hexdigit()))?.to_string(),
                            name: clean_name(p["name"].as_str()?),
                            tracks: p["tracks"].as_array()?.iter().filter_map(Track::from_json).take(MAX_TRACKS).collect(),
                        })
                    })
                    .take(MAX_LISTS)
                    .collect()
            })
            .unwrap_or_default();
        Store { items: Mutex::new(items) }
    }

    fn save(items: &[Playlist]) {
        let v = json!({"playlists": items.iter().map(|p| json!({
            "id": p.id, "name": p.name, "tracks": p.tracks.iter().map(Track::to_json).collect::<Vec<_>>()
        })).collect::<Vec<_>>()});
        let dir = util::config_dir();
        let tmp = dir.join("playlists.json.tmp");
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("playlists.json"));
        }
    }

    pub fn list(&self) -> Vec<Value> {
        lock(&self.items).iter().map(|p| json!({"id": p.id, "name": p.name, "count": p.tracks.len(), "thumb": p.tracks.first().map(|t| t.thumb.clone()).unwrap_or_default()})).collect()
    }

    pub fn get(&self, id: &str) -> Option<Playlist> {
        lock(&self.items).iter().find(|p| p.id == id).cloned()
    }

    pub fn create(&self, name: &str, tracks: Vec<Track>) -> Result<String, String> {
        let mut g = lock(&self.items);
        if g.len() >= MAX_LISTS {
            return Err("too many playlists".into());
        }
        let id = new_token()[..8].to_string();
        g.push(Playlist { id: id.clone(), name: clean_name(name), tracks: dedupe(tracks) });
        Self::save(&g);
        Ok(id)
    }

    /// Returns number of tracks actually added (duplicates are skipped).
    pub fn add(&self, id: &str, tracks: Vec<Track>) -> Option<usize> {
        let mut g = lock(&self.items);
        let p = g.iter_mut().find(|p| p.id == id)?;
        let mut n = 0;
        for t in tracks {
            if p.tracks.len() < MAX_TRACKS && !p.tracks.iter().any(|x| x.id == t.id) {
                p.tracks.push(t);
                n += 1;
            }
        }
        Self::save(&g);
        Some(n)
    }

    pub fn remove_at(&self, id: &str, i: usize) -> bool {
        let mut g = lock(&self.items);
        let ok = g.iter_mut().find(|p| p.id == id).map(|p| i < p.tracks.len() && { p.tracks.remove(i); true }).unwrap_or(false);
        if ok {
            Self::save(&g);
        }
        ok
    }

    pub fn rename(&self, id: &str, name: &str) -> bool {
        let mut g = lock(&self.items);
        let ok = g.iter_mut().find(|p| p.id == id).map(|p| p.name = clean_name(name)).is_some();
        if ok {
            Self::save(&g);
        }
        ok
    }

    pub fn delete(&self, id: &str) -> bool {
        let mut g = lock(&self.items);
        let n = g.len();
        g.retain(|p| p.id != id);
        let ok = g.len() != n;
        if ok {
            Self::save(&g);
        }
        ok
    }
}

pub fn dedupe(tracks: Vec<Track>) -> Vec<Track> {
    let mut seen = std::collections::HashSet::new();
    tracks.into_iter().filter(|t| seen.insert(t.id.clone())).take(MAX_TRACKS).collect()
}

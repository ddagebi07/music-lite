use crate::util::{self, new_token};
use serde_json::{json, Value};

pub struct Config {
    pub token: String,
    pub port: u16,
    pub volume: i64,
    pub radio: bool,
    pub last_ytdlp_check: u64,
    /// optional: let yt-dlp use this browser's YouTube cookies (fixes 'confirm you're not a bot', enables Premium quality)
    pub cookies_browser: String,
    /// action -> combination such as "Win+ScrollLock" (missing = default, empty = disabled)
    pub hotkeys: std::collections::BTreeMap<String, String>,
}

impl Config {
    pub fn load() -> Config {
        let p = util::config_dir().join("config.json");
        let v: Value = std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        let token = v["token"]
            .as_str()
            .filter(|t| t.len() >= 32)
            .map(str::to_string)
            .unwrap_or_else(new_token);
        let c = Config {
            token,
            port: v["port"].as_u64().filter(|p| *p > 1023 && *p < 65536).unwrap_or(8765) as u16,
            volume: v["volume"].as_i64().unwrap_or(70).clamp(0, 100),
            radio: v["radio"].as_bool().unwrap_or(true),
            last_ytdlp_check: v["last_ytdlp_check"].as_u64().unwrap_or(0),
            // validated: it ends up on a command line
            cookies_browser: v["cookies_browser"].as_str().filter(|b| b.len() < 20 && b.bytes().all(|c| c.is_ascii_alphanumeric())).unwrap_or("").to_string(),
            hotkeys: v["hotkeys"].as_object().map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default(),
        };
        c.save();
        c
    }

    pub fn save(&self) {
        let v = json!({
            "token": self.token, "port": self.port, "volume": self.volume,
            "radio": self.radio, "last_ytdlp_check": self.last_ytdlp_check,
            "cookies_browser": self.cookies_browser, "hotkeys": self.hotkeys,
        });
        let dir = util::config_dir();
        let tmp = dir.join("config.json.tmp");
        // write-then-rename so a crash can never leave a half-written config
        if std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("config.json"));
        }
    }

    /// Effective combination text for an action.
    pub fn hotkey(&self, action: &str) -> String {
        self.hotkeys
            .get(action)
            .cloned()
            .or_else(|| crate::hotkeys::ACTIONS.iter().find(|a| a.0 == action).map(|a| a.2.to_string()))
            .unwrap_or_default()
    }
}

//! Global keyboard shortcuts: parsing, defaults and registration status.
//! Parsing is platform independent (and unit-tested); registration happens in tray.rs (Windows).
use crate::util::lock;
use std::sync::Mutex;

pub const MOD_ALT: u32 = 1;
pub const MOD_CONTROL: u32 = 2;
pub const MOD_SHIFT: u32 = 4;
pub const MOD_WIN: u32 = 8;

/// (config key, label, default combination)
pub const ACTIONS: [(&str, &str, &str); 7] = [
    ("play_pause", "Play / Pause", "Ctrl+Alt+Space"),
    ("next", "Next track", "Ctrl+Alt+Right"),
    ("prev", "Previous track", "Ctrl+Alt+Left"),
    ("vol_up", "Volume up", "Ctrl+Alt+Up"),
    ("vol_down", "Volume down", "Ctrl+Alt+Down"),
    ("mute", "Mute / Unmute", "Ctrl+Alt+End"),
    ("show", "Show / hide player window", "Ctrl+Alt+M"),
];

#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Combo {
    pub mods: u32,
    pub vk: u32,
}

/// Registration result per action, filled in by the tray thread.
pub static STATUS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

#[cfg_attr(not(windows), allow(dead_code))]
pub fn set_status(action: &str, s: &str) {
    let mut g = lock(&STATUS);
    g.retain(|(a, _)| a != action);
    g.push((action.to_string(), s.to_string()));
}

pub fn status_of(action: &str) -> String {
    lock(&STATUS).iter().find(|(a, _)| a == action).map(|(_, s)| s.clone()).unwrap_or_default()
}

fn key_vk(k: &str) -> Option<(u32, bool)> {
    // (virtual-key code, may be used without a modifier)
    let l = k.to_ascii_lowercase();
    let b = l.as_bytes();
    if b.len() == 1 {
        let c = b[0];
        if c.is_ascii_lowercase() {
            return Some((c.to_ascii_uppercase() as u32, false));
        }
        if c.is_ascii_digit() {
            return Some((c as u32, false));
        }
        return match c {
            b'-' => Some((0xBD, false)),
            b'=' => Some((0xBB, false)),
            b',' => Some((0xBC, false)),
            b'.' => Some((0xBE, false)),
            _ => None,
        };
    }
    if let Some(n) = l.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some((0x6F + n, true));
        }
    }
    if let Some(n) = l.strip_prefix("numpad").and_then(|n| n.parse::<u32>().ok()) {
        if n <= 9 {
            return Some((0x60 + n, false));
        }
    }
    Some(match l.as_str() {
        "space" => (0x20, false),
        "enter" | "return" => (0x0D, false),
        "tab" => (0x09, false),
        "esc" | "escape" => (0x1B, false),
        "left" => (0x25, false),
        "up" => (0x26, false),
        "right" => (0x27, false),
        "down" => (0x28, false),
        "home" => (0x24, false),
        "end" => (0x23, false),
        "pageup" | "pgup" => (0x21, false),
        "pagedown" | "pgdn" => (0x22, false),
        "insert" | "ins" => (0x2D, false),
        "delete" | "del" => (0x2E, false),
        "prtsc" | "prt" | "printscreen" | "snapshot" => (0x2C, true),
        "scrolllock" | "scrlk" | "scroll" | "scr" => (0x91, true),
        "pause" | "break" => (0x13, true),
        "numlock" => (0x90, true),
        _ => return None,
    })
}

/// "Win+ScrollLock", "ctrl + alt + K", "F9" ... An empty string means "disabled" (Ok(None)).
pub fn parse(s: &str) -> Result<Option<Combo>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let (mut mods, mut key) = (0u32, None);
    for part in s.split('+').map(str::trim) {
        let m = match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => MOD_CONTROL,
            "alt" => MOD_ALT,
            "shift" => MOD_SHIFT,
            "win" | "windows" | "super" | "meta" => MOD_WIN,
            _ => 0,
        };
        if m != 0 {
            mods |= m;
        } else if key.is_some() {
            return Err(format!("only one non-modifier key allowed (\"{part}\")"));
        } else {
            key = Some(part);
        }
    }
    let k = key.ok_or("no key given")?;
    let (vk, bare_ok) = key_vk(k).ok_or_else(|| format!("unknown key \"{k}\""))?;
    if mods == 0 && !bare_ok {
        return Err(format!("\"{k}\" needs a modifier (Ctrl, Alt, Shift or Win)"));
    }
    if mods == MOD_CONTROL | MOD_ALT && vk == 0x2E {
        return Err("Ctrl+Alt+Delete is reserved by Windows".into());
    }
    Ok(Some(Combo { mods, vk }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_examples() {
        assert_eq!(parse("Win+ScrollLock").unwrap(), Some(Combo { mods: MOD_WIN, vk: 0x91 }));
        assert_eq!(parse("win + prt").unwrap(), Some(Combo { mods: MOD_WIN, vk: 0x2C }));
        assert_eq!(parse("Ctrl+Alt+Space").unwrap(), Some(Combo { mods: MOD_CONTROL | MOD_ALT, vk: 0x20 }));
        assert_eq!(parse("F9").unwrap(), Some(Combo { mods: 0, vk: 0x78 }));
        assert_eq!(parse("").unwrap(), None);
    }
    #[test]
    fn rejects_bad_input() {
        assert!(parse("Space").is_err()); // would steal the space bar everywhere
        assert!(parse("Ctrl+Alt").is_err());
        assert!(parse("Ctrl+Q+W").is_err());
        assert!(parse("Ctrl+Banana").is_err());
        assert!(parse("Ctrl+Alt+Del").is_err());
    }
    #[test]
    fn defaults_are_valid_and_distinct() {
        let mut seen = vec![];
        for (_, _, d) in ACTIONS {
            let c = parse(d).unwrap().unwrap();
            assert!(!seen.contains(&(c.mods, c.vk)));
            seen.push((c.mods, c.vk));
        }
    }
}

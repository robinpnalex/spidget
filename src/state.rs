use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use serde::{Deserialize, Serialize};

pub const SHADOW_PAD: i32 = 14;
pub const DEFAULT_CARD_W_FULL: i32 = 640;
pub const DEFAULT_CARD_W_COMPACT: i32 = 320;
pub const DEFAULT_CARD_H: i32 = 216;
pub const MIN_CARD_W_FULL: i32 = 440;
pub const MAX_CARD_W_FULL: i32 = 1200;
pub const MIN_CARD_W_COMPACT: i32 = 220;
pub const MAX_CARD_W_COMPACT: i32 = 650;
pub const MIN_CARD_H: i32 = 160;
pub const MAX_CARD_H: i32 = 520;
pub const CORNER_R: f32 = 16.0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackInfo {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub art_url: String,
    pub duration_us: i64,
}

impl TrackInfo {
    pub fn duration_sec(&self) -> f64 {
        (self.duration_us.max(0) as f64) / 1_000_000.0
    }

    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.artist, self.title, self.album)
    }
}

#[derive(Clone, Debug)]
pub struct PlayerState {
    pub connected: bool,
    pub bus_name: String,
    pub playback_status: String, // "Playing" | "Paused" | "Stopped"
    pub track: TrackInfo,
    pub position_us: i64,
    pub position_at: Instant,
    pub shuffle: bool,
    pub loop_status: String, // "None" | "Playlist" | "Track"
    pub volume: f64,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            connected: false,
            bus_name: String::new(),
            playback_status: "Stopped".to_string(),
            track: TrackInfo::default(),
            position_us: 0,
            position_at: Instant::now(),
            shuffle: false,
            loop_status: "None".to_string(),
            volume: 0.8,
        }
    }
}

impl PlayerState {
    pub fn is_playing(&self) -> bool {
        self.connected && self.playback_status == "Playing"
    }

    pub fn current_position_sec(&self) -> f64 {
        let base = (self.position_us.max(0) as f64) / 1_000_000.0;
        let pos = if self.is_playing() {
            base + self.position_at.elapsed().as_secs_f64()
        } else {
            base
        };
        let dur = self.track.duration_sec();
        if dur > 0.0 {
            pos.min(dur)
        } else {
            pos.max(0.0)
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub always_on_top: bool,
    pub sticky: bool,
    pub show_lyrics: bool,
    pub card_w_full: i32,
    pub card_w_compact: i32,
    pub card_h: i32,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            always_on_top: true,
            sticky: false,
            show_lyrics: true,
            card_w_full: DEFAULT_CARD_W_FULL,
            card_w_compact: DEFAULT_CARD_W_COMPACT,
            card_h: DEFAULT_CARD_H,
        }
    }
}

impl Prefs {
    pub fn clamp(&mut self) {
        self.card_w_full = self.card_w_full.clamp(MIN_CARD_W_FULL, MAX_CARD_W_FULL);
        self.card_w_compact = self
            .card_w_compact
            .clamp(MIN_CARD_W_COMPACT, MAX_CARD_W_COMPACT);
        self.card_h = self.card_h.clamp(MIN_CARD_H, MAX_CARD_H);
    }

    pub fn load() -> Self {
        let mut p: Self = config_dir()
            .and_then(|d| std::fs::read_to_string(d.join("state.json")).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        p.clamp();
        p
    }

    pub fn save(&self) {
        if let Some(dir) = config_dir() {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let tmp = dir.join("state.json.tmp");
                let dst = dir.join("state.json");
                if std::fs::write(&tmp, json).is_ok() {
                    let _ = std::fs::rename(&tmp, &dst);
                }
            }
        }
    }
}

pub fn load_favorites() -> HashSet<String> {
    config_dir()
        .and_then(|d| std::fs::read_to_string(d.join("favorites.json")).ok())
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

pub fn save_favorites(favs: &HashSet<String>) {
    if let Some(dir) = config_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let mut sorted: Vec<&String> = favs.iter().collect();
        sorted.sort();
        if let Ok(json) = serde_json::to_string_pretty(&sorted) {
            let _ = std::fs::write(dir.join("favorites.json"), json);
        }
    }
}

pub fn config_dir() -> Option<PathBuf> {
    Some(dirs_next::config_dir()?.join("spidget"))
}

pub fn cache_dir() -> Option<PathBuf> {
    Some(dirs_next::cache_dir()?.join("spidget"))
}

pub fn fnv1a_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

pub fn format_mmss(sec: f64) -> String {
    let s = sec.max(0.0).floor() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

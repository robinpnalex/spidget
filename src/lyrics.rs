use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::{cache_dir, fnv1a_hex};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LyricLine {
    pub t: f64,
    pub s: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LyricsResult {
    pub synced: bool,
    pub instrumental: bool,
    pub lines: Vec<LyricLine>,
}

impl LyricsResult {
    pub fn active_index(&self, pos_sec: f64) -> isize {
        if !self.synced || self.lines.is_empty() {
            return -1;
        }
        let target = pos_sec + 0.15;
        let mut lo = 0isize;
        let mut hi = (self.lines.len() as isize) - 1;
        let mut ans = -1isize;
        while lo <= hi {
            let mid = (lo + hi) / 2;
            if self.lines[mid as usize].t <= target {
                ans = mid;
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        ans
    }

    pub fn line_progress(&self, idx: isize, pos_sec: f64) -> f32 {
        if !self.synced || idx < 0 || (idx as usize) >= self.lines.len() {
            return 1.0;
        }
        let i = idx as usize;
        let start = self.lines[i].t;
        let end = if i + 1 < self.lines.len() {
            (start + 0.6).max(self.lines[i + 1].t)
        } else {
            start + 4.0
        };
        ((pos_sec - start) / (end - start)).clamp(0.0, 1.0) as f32
    }
}

pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let mut entries: Vec<(f64, String)> = Vec::new();
    for raw_line in raw.lines() {
        let mut rest = raw_line.trim();
        let mut stamps: Vec<f64> = Vec::new();
        while rest.starts_with('[') {
            let Some(close) = rest.find(']') else {
                break;
            };
            let inside = &rest[1..close];
            if let Some(ts) = parse_timestamp(inside) {
                stamps.push(ts);
                rest = rest[close + 1..].trim_start();
            } else {
                break;
            }
        }
        if stamps.is_empty() {
            continue;
        }
        let text = rest.trim().to_string();
        for ts in stamps {
            entries.push((ts, text.clone()));
        }
    }
    entries.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut lines: Vec<LyricLine> = Vec::new();
    for (t, s) in entries {
        if s.is_empty() {
            if lines.last().is_some_and(|l| l.s != "♪") {
                lines.push(LyricLine {
                    t,
                    s: "♪".to_string(),
                });
            }
        } else {
            lines.push(LyricLine { t, s });
        }
    }
    while lines.last().is_some_and(|l| l.s == "♪") {
        lines.pop();
    }
    lines
}

fn parse_timestamp(s: &str) -> Option<f64> {
    let (m_str, sec_part) = s.split_once(':')?;
    let mins: f64 = m_str.parse().ok()?;
    let (s_str, frac_str) = sec_part
        .split_once('.')
        .or_else(|| sec_part.split_once(':'))
        .unwrap_or((sec_part, ""));
    let secs: f64 = s_str.parse().ok()?;
    let frac = if frac_str.is_empty() {
        0.0
    } else {
        let v: f64 = frac_str.parse().ok()?;
        v / 10f64.powi(frac_str.len() as i32)
    };
    Some(mins * 60.0 + secs + frac)
}

#[derive(Serialize, Deserialize)]
struct CachedLyrics {
    #[serde(default)]
    miss: bool,
    #[serde(default)]
    synced: bool,
    #[serde(default)]
    instrumental: bool,
    #[serde(default)]
    lines: Vec<LyricLine>,
}

fn parse_api_record(v: &Value) -> Option<LyricsResult> {
    if v["instrumental"].as_bool() == Some(true) {
        return Some(LyricsResult {
            synced: false,
            instrumental: true,
            lines: Vec::new(),
        });
    }
    if let Some(synced) = v["syncedLyrics"].as_str().filter(|s| !s.trim().is_empty()) {
        let lines = parse_lrc(synced);
        if !lines.is_empty() {
            return Some(LyricsResult {
                synced: true,
                instrumental: false,
                lines,
            });
        }
    }
    if let Some(plain) = v["plainLyrics"].as_str().filter(|s| !s.trim().is_empty()) {
        let lines: Vec<LyricLine> = plain
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| LyricLine {
                t: 0.0,
                s: s.to_string(),
            })
            .collect();
        if !lines.is_empty() {
            return Some(LyricsResult {
                synced: false,
                instrumental: false,
                lines,
            });
        }
    }
    None
}

fn fetch_json(url: &str) -> Option<Value> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(8)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut resp = agent
        .get(url)
        .header("User-Agent", "spidget/0.1")
        .call()
        .ok()?;
    resp.body_mut().read_json::<Value>().ok()
}

pub fn fetch_lyrics(
    artist: &str,
    title: &str,
    album: &str,
    duration_sec: f64,
) -> Option<LyricsResult> {
    if title.is_empty() {
        return None;
    }
    let primary_artist = artist.split(',').next().unwrap_or("").trim();
    let key = fnv1a_hex(&format!(
        "{}|{}|{}",
        primary_artist.to_lowercase(),
        title.to_lowercase(),
        album.to_lowercase()
    ));
    let cache_path = cache_dir().map(|d| d.join("lyrics").join(format!("{key}.json")));

    if let Some(ref p) = cache_path {
        if let Ok(text) = std::fs::read_to_string(p) {
            if let Ok(c) = serde_json::from_str::<CachedLyrics>(&text) {
                return if c.miss {
                    None
                } else {
                    Some(LyricsResult {
                        synced: c.synced,
                        instrumental: c.instrumental,
                        lines: c.lines,
                    })
                };
            }
        }
    }

    let mut get_url = url::Url::parse("https://lrclib.net/api/get").ok()?;
    {
        let mut q = get_url.query_pairs_mut();
        q.append_pair("artist_name", primary_artist);
        q.append_pair("track_name", title);
        q.append_pair("album_name", album);
        if duration_sec > 0.0 {
            q.append_pair("duration", &format!("{}", duration_sec.round() as u64));
        }
    }
    let mut result = fetch_json(get_url.as_str()).and_then(|v| parse_api_record(&v));

    // Fallback to search endpoint
    if result.is_none() {
        let clean_title = strip_brackets(title);
        let mut search_url = url::Url::parse("https://lrclib.net/api/search").ok()?;
        search_url
            .query_pairs_mut()
            .append_pair("q", format!("{primary_artist} {clean_title}").trim());
        if let Some(Value::Array(mut items)) = fetch_json(search_url.as_str()) {
            items.sort_by(|a, b| {
                let sa = score_candidate(a, duration_sec);
                let sb = score_candidate(b, duration_sec);
                sb.0.cmp(&sa.0).then_with(|| sb.1.total_cmp(&sa.1))
            });
            for item in &items {
                if let Some(r) = parse_api_record(item) {
                    result = Some(r);
                    break;
                }
            }
        }
    }

    if let Some(ref p) = cache_path {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let cached = match &result {
            Some(r) => CachedLyrics {
                miss: false,
                synced: r.synced,
                instrumental: r.instrumental,
                lines: r.lines.clone(),
            },
            None => CachedLyrics {
                miss: true,
                synced: false,
                instrumental: false,
                lines: Vec::new(),
            },
        };
        if let Ok(json) = serde_json::to_string(&cached) {
            let _ = std::fs::write(p, json);
        }
    }

    result
}

fn score_candidate(v: &Value, dur: f64) -> (u8, f64) {
    let has_sync = if v["syncedLyrics"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
    {
        1
    } else {
        0
    };
    let d = v["duration"].as_f64().unwrap_or(0.0);
    let diff = if d > 0.0 && dur > 0.0 {
        (d - dur).abs()
    } else {
        30.0
    };
    (has_sync, -diff)
}

fn strip_brackets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0u32;
    for ch in s.chars() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let t = out.trim();
    if t.is_empty() {
        s.to_string()
    } else {
        t.to_string()
    }
}

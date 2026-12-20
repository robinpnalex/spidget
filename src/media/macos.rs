use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use super::{normalize_art_url, MediaCmd, MediaHandle, MediaUpdate};
use crate::state::{PlayerState, TrackInfo};

const SPOTIFY_POLL_SCRIPT: &str = r#"
if application "Spotify" is running then
    tell application "Spotify"
        set st to player state as string
        if st is "stopped" then
            return "STOPPED"
        end if
        set t_id to id of current track
        set t_name to name of current track
        set t_artist to artist of current track
        set t_album to album of current track
        set t_art to artwork url of current track
        set t_dur to duration of current track
        set t_pos to player position
        set t_vol to sound volume
        set t_shuf to shuffling
        set t_rep to repeating
        return "SPOTIFY" & linefeed & st & linefeed & t_id & linefeed & t_name & linefeed & t_artist & linefeed & t_album & linefeed & t_art & linefeed & t_dur & linefeed & t_pos & linefeed & t_vol & linefeed & t_shuf & linefeed & t_rep
    end tell
end if
if application "Music" is running then
    tell application "Music"
        set st to player state as string
        if st is "stopped" then
            return "STOPPED"
        end if
        set t_name to name of current track
        set t_artist to artist of current track
        set t_album to album of current track
        set t_dur to (duration of current track) * 1000
        set t_pos to player position
        set t_vol to sound volume
        set t_shuf to shuffle enabled
        set t_rep to song repeat as string
        return "MUSIC" & linefeed & st & linefeed & "" & linefeed & t_name & linefeed & t_artist & linefeed & t_album & linefeed & "" & linefeed & t_dur & linefeed & t_pos & linefeed & t_vol & linefeed & t_shuf & linefeed & t_rep
    end tell
end if
return "NONE"
"#;

pub fn spawn(wake_fn: Box<dyn Fn() + Send + Sync>) -> MediaHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<MediaCmd>();
    let (update_tx, update_rx) = mpsc::channel::<MediaUpdate>();

    thread::spawn(move || {
        let mut state = PlayerState::default();
        let mut last_track_key = String::new();

        poll_once(&mut state, &mut last_track_key, &update_tx, &*wake_fn);

        loop {
            let timeout = if state.is_playing() {
                Duration::from_millis(1200)
            } else {
                Duration::from_millis(2500)
            };
            match cmd_rx.recv_timeout(timeout) {
                Ok(cmd) => {
                    handle_cmd(&mut state, cmd);
                    while let Ok(next_cmd) = cmd_rx.try_recv() {
                        handle_cmd(&mut state, next_cmd);
                    }
                    poll_once(&mut state, &mut last_track_key, &update_tx, &*wake_fn);
                }
                Err(RecvTimeoutError::Timeout) => {
                    poll_once(&mut state, &mut last_track_key, &update_tx, &*wake_fn);
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    MediaHandle { cmd_tx, update_rx }
}

fn run_osascript(script: &str) -> Option<String> {
    let out = Command::new("osascript")
        .args(["-e", script])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn poll_once(
    state: &mut PlayerState,
    last_track_key: &mut String,
    update_tx: &mpsc::Sender<MediaUpdate>,
    wake_fn: &(dyn Fn() + Send + Sync),
) {
    let Some(raw) = run_osascript(SPOTIFY_POLL_SCRIPT) else {
        return;
    };
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() || lines[0] == "NONE" || lines[0] == "STOPPED" || lines.len() < 12 {
        if state.connected {
            *state = PlayerState::default();
            last_track_key.clear();
            let _ = update_tx.send(MediaUpdate {
                state: state.clone(),
                track_changed: true,
                cover_bytes: None,
            });
            wake_fn();
        }
        return;
    }

    let app = lines[0];
    let status = match lines[1].to_lowercase().as_str() {
        "playing" => "Playing",
        "paused" => "Paused",
        _ => "Stopped",
    };
    let dur_ms: f64 = lines[7].replace(',', ".").parse().unwrap_or(0.0);
    let pos_sec: f64 = lines[8].replace(',', ".").parse().unwrap_or(0.0);
    let vol_pct: f64 = lines[9].parse().unwrap_or(80.0);
    let shuffle = lines[10].eq_ignore_ascii_case("true");
    let loop_status = match lines[11].to_lowercase().as_str() {
        "true" | "all" => "Playlist",
        "one" => "Track",
        _ => "None",
    };

    let track = TrackInfo {
        track_id: lines[2].to_string(),
        title: lines[3].to_string(),
        artist: lines[4].to_string(),
        album: lines[5].to_string(),
        art_url: normalize_art_url(lines[6]),
        duration_us: (dur_ms * 1000.0) as i64,
    };

    let key = track.key();
    let track_changed = key != *last_track_key;
    if track_changed {
        *last_track_key = key;
    }

    state.connected = true;
    state.bus_name = app.to_string();
    state.playback_status = status.to_string();
    state.track = track;
    state.position_us = (pos_sec * 1_000_000.0) as i64;
    state.position_at = Instant::now();
    state.volume = (vol_pct / 100.0).clamp(0.0, 1.0);
    state.shuffle = shuffle;
    state.loop_status = loop_status.to_string();

    let _ = update_tx.send(MediaUpdate {
        state: state.clone(),
        track_changed,
        cover_bytes: None,
    });
    wake_fn();
}

fn handle_cmd(state: &mut PlayerState, cmd: MediaCmd) {
    if !state.connected {
        return;
    }
    let app = if state.bus_name == "MUSIC" {
        "Music"
    } else {
        "Spotify"
    };
    match cmd {
        MediaCmd::PlayPause => {
            let _ = run_osascript(&format!("tell application \"{app}\" to playpause"));
        }
        MediaCmd::Next => {
            let _ = run_osascript(&format!("tell application \"{app}\" to next track"));
        }
        MediaCmd::Previous => {
            let _ = run_osascript(&format!("tell application \"{app}\" to previous track"));
        }
        MediaCmd::SeekFraction(frac) => {
            let dur = state.track.duration_sec();
            if dur > 0.0 {
                let target = dur * frac.clamp(0.0, 1.0);
                let _ = run_osascript(&format!(
                    "tell application \"{app}\" to set player position to {target:.2}"
                ));
                state.position_us = (target * 1_000_000.0) as i64;
                state.position_at = Instant::now();
            }
        }
        MediaCmd::ToggleShuffle => {
            state.shuffle = !state.shuffle;
            let val = if state.shuffle { "true" } else { "false" };
            let prop = if app == "Music" {
                "shuffle enabled"
            } else {
                "shuffling"
            };
            let _ = run_osascript(&format!(
                "tell application \"{app}\" to set {prop} to {val}"
            ));
        }
        MediaCmd::CycleLoop => {
            if app == "Music" {
                let (next_state, val) = match state.loop_status.as_str() {
                    "None" => ("Playlist", "all"),
                    "Playlist" => ("Track", "one"),
                    _ => ("None", "off"),
                };
                state.loop_status = next_state.to_string();
                let _ = run_osascript(&format!(
                    "tell application \"Music\" to set song repeat to {val}"
                ));
            } else {
                let enable = state.loop_status == "None";
                state.loop_status = if enable { "Playlist" } else { "None" }.to_string();
                let val = if enable { "true" } else { "false" };
                let _ = run_osascript(&format!(
                    "tell application \"Spotify\" to set repeating to {val}"
                ));
            }
        }
        MediaCmd::SetVolume(vol) => {
            state.volume = vol.clamp(0.0, 1.0);
            let pct = (state.volume * 100.0).round() as i32;
            let _ = run_osascript(&format!(
                "tell application \"{app}\" to set sound volume to {pct}"
            ));
        }
        MediaCmd::AdjustVolume(delta) => {
            state.volume = (state.volume + delta).clamp(0.0, 1.0);
            let pct = (state.volume * 100.0).round() as i32;
            let _ = run_osascript(&format!(
                "tell application \"{app}\" to set sound volume to {pct}"
            ));
        }
        MediaCmd::Refresh => {}
    }
}

use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Media::MediaPlaybackAutoRepeatMode;
use windows::Storage::Streams::{Buffer, InputStreamOptions};

use super::{MediaCmd, MediaHandle, MediaUpdate};
use crate::state::{PlayerState, TrackInfo};

pub fn spawn(wake_fn: Box<dyn Fn() + Send + Sync>) -> MediaHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<MediaCmd>();
    let (update_tx, update_rx) = mpsc::channel::<MediaUpdate>();

    thread::spawn(move || {
        let Ok(manager) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
            .and_then(|op| op.get())
        else {
            return;
        };

        let mut state = PlayerState::default();
        let mut last_track_key = String::new();

        poll_once(
            &manager,
            &mut state,
            &mut last_track_key,
            &update_tx,
            &*wake_fn,
        );

        loop {
            let timeout = if state.is_playing() {
                Duration::from_millis(1200)
            } else {
                Duration::from_millis(2000)
            };
            match cmd_rx.recv_timeout(timeout) {
                Ok(cmd) => {
                    handle_cmd(&manager, &mut state, cmd);
                    while let Ok(next_cmd) = cmd_rx.try_recv() {
                        handle_cmd(&manager, &mut state, next_cmd);
                    }
                    poll_once(
                        &manager,
                        &mut state,
                        &mut last_track_key,
                        &update_tx,
                        &*wake_fn,
                    );
                }
                Err(RecvTimeoutError::Timeout) => {
                    poll_once(
                        &manager,
                        &mut state,
                        &mut last_track_key,
                        &update_tx,
                        &*wake_fn,
                    );
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    MediaHandle { cmd_tx, update_rx }
}

fn pick_session(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    if let Ok(sessions) = manager.GetSessions() {
        let mut fallback = None;
        for i in 0..sessions.Size().unwrap_or(0) {
            if let Ok(s) = sessions.GetAt(i) {
                let id = s
                    .SourceAppUserModelId()
                    .map(|h| h.to_string().to_lowercase())
                    .unwrap_or_default();
                if id.contains("spotify") {
                    return Some(s);
                }
                if fallback.is_none() {
                    fallback = Some(s);
                }
            }
        }
        if fallback.is_some() {
            return fallback;
        }
    }
    manager.GetCurrentSession().ok()
}

fn read_thumbnail(
    props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties,
) -> Option<Vec<u8>> {
    let thumb = props.Thumbnail().ok()?;
    let stream = thumb.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()? as u32;
    if size == 0 || size > 10 * 1024 * 1024 {
        return None;
    }
    let buf = Buffer::Create(size).ok()?;
    let _ = stream
        .ReadAsync(&buf, size, InputStreamOptions::ReadAhead)
        .ok()?
        .get()
        .ok()?;
    let len = buf.Length().ok()? as usize;
    let reader = windows::Storage::Streams::DataReader::FromBuffer(&buf).ok()?;
    let mut out = vec![0u8; len];
    reader.ReadBytes(&mut out).ok()?;
    Some(out)
}

fn poll_once(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    state: &mut PlayerState,
    last_track_key: &mut String,
    update_tx: &mpsc::Sender<MediaUpdate>,
    wake_fn: &(dyn Fn() + Send + Sync),
) {
    let Some(session) = pick_session(manager) else {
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
    };

    let Ok(pb) = session.GetPlaybackInfo() else {
        return;
    };
    let status = match pb.PlaybackStatus() {
        Ok(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing) => "Playing",
        Ok(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused) => "Paused",
        _ => "Stopped",
    };

    let shuffle = pb
        .IsShuffleActive()
        .ok()
        .and_then(|r| r.Value().ok())
        .unwrap_or(false);

    let loop_status = match pb.AutoRepeatMode().ok().and_then(|r| r.Value().ok()) {
        Some(MediaPlaybackAutoRepeatMode::List) => "Playlist",
        Some(MediaPlaybackAutoRepeatMode::Track) => "Track",
        _ => "None",
    };

    let (pos_us, dur_us) = match session.GetTimelineProperties() {
        Ok(tl) => {
            // WinRT TimeSpan Duration is in 100ns ticks -> divide by 10 for microseconds
            let pos = tl.Position().map(|d| d.Duration / 10).unwrap_or(0);
            let end = tl.EndTime().map(|d| d.Duration / 10).unwrap_or(0);
            (pos.max(0), end.max(0))
        }
        Err(_) => (state.position_us, state.track.duration_us),
    };

    let mut cover_bytes = None;
    let mut track = state.track.clone();
    track.duration_us = dur_us;

    if let Ok(op) = session.TryGetMediaPropertiesAsync() {
        if let Ok(props) = op.get() {
            let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
            let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
            let album = props
                .AlbumTitle()
                .map(|s| s.to_string())
                .unwrap_or_default();
            track.title = title;
            track.artist = artist;
            track.album = album;
            if track.key() != *last_track_key {
                cover_bytes = read_thumbnail(&props);
            }
        }
    }

    let key = track.key();
    let track_changed = key != *last_track_key;
    if track_changed {
        *last_track_key = key;
    }

    state.connected = true;
    state.bus_name = session
        .SourceAppUserModelId()
        .map(|s| s.to_string())
        .unwrap_or_default();
    state.playback_status = status.to_string();
    state.track = track;
    state.position_us = pos_us;
    state.position_at = Instant::now();
    state.shuffle = shuffle;
    state.loop_status = loop_status.to_string();

    let _ = update_tx.send(MediaUpdate {
        state: state.clone(),
        track_changed,
        cover_bytes,
    });
    wake_fn();
}

fn handle_cmd(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    state: &mut PlayerState,
    cmd: MediaCmd,
) {
    let Some(session) = pick_session(manager) else {
        return;
    };
    match cmd {
        MediaCmd::PlayPause => {
            if let Ok(op) = session.TryTogglePlayPauseAsync() {
                let _ = op.get();
            }
        }
        MediaCmd::Next => {
            if let Ok(op) = session.TrySkipNextAsync() {
                let _ = op.get();
            }
        }
        MediaCmd::Previous => {
            if let Ok(op) = session.TrySkipPreviousAsync() {
                let _ = op.get();
            }
        }
        MediaCmd::SeekFraction(frac) => {
            let dur = state.track.duration_us;
            if dur > 0 {
                let target_us = ((dur as f64) * frac.clamp(0.0, 1.0)) as i64;
                // WinRT expects 100ns ticks
                if let Ok(op) = session.TryChangePlaybackPositionAsync(target_us * 10) {
                    let _ = op.get();
                }
                state.position_us = target_us;
                state.position_at = Instant::now();
            }
        }
        MediaCmd::ToggleShuffle => {
            state.shuffle = !state.shuffle;
            if let Ok(op) = session.TryChangeShuffleActiveAsync(state.shuffle) {
                let _ = op.get();
            }
        }
        MediaCmd::CycleLoop => {
            let (next_str, mode) = match state.loop_status.as_str() {
                "None" => ("Playlist", MediaPlaybackAutoRepeatMode::List),
                "Playlist" => ("Track", MediaPlaybackAutoRepeatMode::Track),
                _ => ("None", MediaPlaybackAutoRepeatMode::None),
            };
            state.loop_status = next_str.to_string();
            if let Ok(op) = session.TryChangeAutoRepeatModeAsync(mode) {
                let _ = op.get();
            }
        }
        MediaCmd::SetVolume(vol) => {
            state.volume = vol.clamp(0.0, 1.0);
        }
        MediaCmd::AdjustVolume(delta) => {
            state.volume = (state.volume + delta).clamp(0.0, 1.0);
        }
        MediaCmd::Refresh => {}
    }
}

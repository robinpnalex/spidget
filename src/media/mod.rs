#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use std::sync::mpsc::{Receiver, Sender};

use crate::state::PlayerState;

#[derive(Debug)]
pub enum MediaCmd {
    PlayPause,
    Next,
    Previous,
    SeekFraction(f64),
    ToggleShuffle,
    CycleLoop,
    SetVolume(f64),
    AdjustVolume(f64),
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Refresh,
}

#[derive(Clone, Debug)]
pub struct MediaUpdate {
    pub state: PlayerState,
    pub track_changed: bool,
    pub cover_bytes: Option<Vec<u8>>,
}

pub struct MediaHandle {
    pub cmd_tx: Sender<MediaCmd>,
    pub update_rx: Receiver<MediaUpdate>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn normalize_art_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("https://open.spotify.com/image/") {
        format!("https://i.scdn.co/image/{rest}")
    } else {
        url.to_string()
    }
}

pub fn spawn_media(wake_fn: Box<dyn Fn() + Send + Sync>) -> MediaHandle {
    #[cfg(target_os = "linux")]
    {
        linux::spawn(wake_fn)
    }
    #[cfg(target_os = "macos")]
    {
        macos::spawn(wake_fn)
    }
    #[cfg(target_os = "windows")]
    {
        windows::spawn(wake_fn)
    }
}

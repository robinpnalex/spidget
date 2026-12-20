use std::collections::HashSet;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::Result;
use image::DynamicImage;
use tiny_skia::Pixmap;

use crate::colors::{extract_palette, Palette};
use crate::lyrics::{fetch_lyrics, LyricsResult};
use crate::media::{spawn_media, MediaCmd, MediaHandle};
use crate::render::{MenuAction, MenuState, Renderer, UiInput};
use crate::state::{
    cache_dir, fnv1a_hex, load_favorites, save_favorites, PlayerState, Prefs, DEFAULT_CARD_H,
    DEFAULT_CARD_W_COMPACT, DEFAULT_CARD_W_FULL, SHADOW_PAD,
};

const RESIZE_EDGE: f32 = 10.0;
const RESIZE_CORNER: f32 = 18.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorKind {
    Default,
    Pointer,
    ResizeEw,
    ResizeNs,
    ResizeNwse,
    ResizeNesw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeDir {
    N,
    S,
    E,
    W,
    Nw,
    Ne,
    Sw,
    Se,
}

impl ResizeDir {
    pub fn cursor(self) -> CursorKind {
        match self {
            Self::E | Self::W => CursorKind::ResizeEw,
            Self::N | Self::S => CursorKind::ResizeNs,
            Self::Nw | Self::Se => CursorKind::ResizeNwse,
            Self::Ne | Self::Sw => CursorKind::ResizeNesw,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppKey {
    Escape,
    Quit,
    Space,
    Left,
    Right,
    Up,
    Down,
    Next,
    Prev,
    ToggleLyrics,
    ScaleUp,
    ScaleDown,
    ScaleReset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppAction {
    SetCursor(CursorKind),
    StartDragWindow,
    StartResizeWindow(ResizeDir),
    ResizeWindow { w: u16, h: u16 },
    SetAlwaysOnTop(bool),
    SetSticky(bool),
    Quit,
}

enum BgResult {
    Art {
        gen: u64,
        img: DynamicImage,
        palette: Palette,
    },
    Lyrics {
        gen: u64,
        result: Option<LyricsResult>,
    },
    RecheckFileArt {
        gen: u64,
        url: String,
    },
}

pub struct App {
    pub prefs: Prefs,
    favorites: HashSet<String>,
    pub player_state: PlayerState,
    palette: Palette,
    target_palette: Palette,
    lyrics: Option<LyricsResult>,
    lyrics_ver: u64,
    lyrics_loading: bool,
    fetch_gen: u64,
    current_track_key: String,
    current_art_sig: (String, u128),
    has_cover: bool,

    lyric_scroll_y: f32,
    lyric_target_scroll_y: f32,
    lyric_manual_offset: f32,
    lyric_manual_until: Instant,

    hover_id: Option<&'static str>,
    hover_resize: Option<ResizeDir>,
    pub resizing: bool,
    scrubbing: bool,
    scrub_fraction: f64,
    show_volume_slider: bool,
    dragging_volume: bool,
    volume_hide_at: Instant,
    menu: MenuState,

    pub dirty: bool,
    last_frame: Instant,

    renderer: Renderer,
    media: MediaHandle,
    bg_tx: Sender<BgResult>,
    bg_rx: Receiver<BgResult>,
    waker: Arc<dyn Fn() + Send + Sync>,
}

impl App {
    pub fn new(waker: Arc<dyn Fn() + Send + Sync>) -> Result<Self> {
        let prefs = Prefs::load();
        let favorites = load_favorites();
        let renderer = Renderer::new()?;
        let wake_clone = Arc::clone(&waker);
        let media = spawn_media(Box::new(move || wake_clone()));
        let (bg_tx, bg_rx) = mpsc::channel();

        Ok(Self {
            prefs,
            favorites,
            player_state: PlayerState::default(),
            palette: Palette::default(),
            target_palette: Palette::default(),
            lyrics: None,
            lyrics_ver: 0,
            lyrics_loading: false,
            fetch_gen: 0,
            current_track_key: String::new(),
            current_art_sig: (String::new(), 0),
            has_cover: false,
            lyric_scroll_y: 0.0,
            lyric_target_scroll_y: 0.0,
            lyric_manual_offset: 0.0,
            lyric_manual_until: Instant::now(),
            hover_id: None,
            hover_resize: None,
            resizing: false,
            scrubbing: false,
            scrub_fraction: 0.0,
            show_volume_slider: false,
            dragging_volume: false,
            volume_hide_at: Instant::now(),
            menu: MenuState::default(),
            dirty: true,
            last_frame: Instant::now(),
            renderer,
            media,
            bg_tx,
            bg_rx,
            waker,
        })
    }

    pub fn card_w(&self) -> i32 {
        if self.prefs.show_lyrics {
            self.prefs.card_w_full
        } else {
            self.prefs.card_w_compact
        }
    }

    pub fn win_size(&self) -> (u16, u16) {
        (
            (self.card_w() + SHADOW_PAD * 2) as u16,
            (self.prefs.card_h + SHADOW_PAD * 2) as u16,
        )
    }

    fn left_w_u32(&self) -> u32 {
        if self.prefs.show_lyrics {
            (self.prefs.card_w_full as f32 * 0.50).ceil() as u32
        } else {
            self.prefs.card_w_compact as u32
        }
    }

    pub fn rebuild_cover(&mut self, fast: bool) {
        self.renderer.rebuild_cover(
            self.left_w_u32(),
            self.prefs.card_h as u32,
            self.prefs.show_lyrics,
            fast,
        );
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub fn set_window_size_from_os(&mut self, win_w: i32, win_h: i32, fast: bool) {
        let cw = win_w - SHADOW_PAD * 2;
        let ch = win_h - SHADOW_PAD * 2;
        if self.prefs.show_lyrics {
            self.prefs.card_w_full = cw;
        } else {
            self.prefs.card_w_compact = cw;
        }
        self.prefs.card_h = ch;
        self.prefs.clamp();
        if !fast {
            self.rebuild_cover(false);
        }
        self.dirty = true;
    }

    pub fn save_position(&mut self, x: i32, y: i32) {
        self.prefs.x = Some(x);
        self.prefs.y = Some(y);
        self.prefs.save();
    }

    pub fn drain_async(&mut self) {
        while let Ok(upd) = self.media.update_rx.try_recv() {
            self.player_state = upd.state;
            self.dirty = true;

            if !self.player_state.connected || self.player_state.track.title.is_empty() {
                self.current_track_key.clear();
                self.current_art_sig = (String::new(), 0);
                self.has_cover = false;
                self.renderer.set_cover(None, 1, 1, self.prefs.show_lyrics);
                self.lyrics = None;
                self.lyrics_ver += 1;
                self.renderer.invalidate_lyrics();
                self.lyrics_loading = false;
                self.target_palette = Palette::default();
            } else {
                let t = self.player_state.track.clone();
                let key = t.key();
                let is_new = upd.track_changed || key != self.current_track_key;
                if is_new {
                    self.current_track_key = key;
                    self.fetch_gen += 1;
                    self.lyrics = None;
                    self.lyrics_ver += 1;
                    self.renderer.invalidate_lyrics();
                    self.lyrics_loading = true;
                    self.lyric_scroll_y = 0.0;
                    self.lyric_target_scroll_y = 0.0;
                    self.lyric_manual_offset = 0.0;
                    self.spawn_lyrics(
                        self.fetch_gen,
                        t.artist.clone(),
                        t.title.clone(),
                        t.album.clone(),
                        t.duration_sec(),
                    );
                }

                if let Some(bytes) = upd.cover_bytes {
                    self.spawn_art_bytes(self.fetch_gen, bytes);
                } else {
                    let sig = art_signature(&t.art_url);
                    if !t.art_url.is_empty()
                        && (is_new || sig != self.current_art_sig || !self.has_cover)
                    {
                        self.current_art_sig = sig;
                        self.spawn_art_url(self.fetch_gen, t.art_url.clone());
                        if is_new && t.art_url.starts_with("file://") {
                            let gen = self.fetch_gen;
                            let url = t.art_url.clone();
                            let tx = self.bg_tx.clone();
                            let waker = Arc::clone(&self.waker);
                            thread::spawn(move || {
                                thread::sleep(Duration::from_millis(450));
                                let _ = tx.send(BgResult::RecheckFileArt { gen, url });
                                waker();
                            });
                        }
                    }
                }
            }
        }

        while let Ok(res) = self.bg_rx.try_recv() {
            match res {
                BgResult::Art {
                    gen,
                    img,
                    palette: pal,
                } if gen == self.fetch_gen => {
                    let lw = self.left_w_u32();
                    self.renderer.set_cover(
                        Some(img),
                        lw,
                        self.prefs.card_h as u32,
                        self.prefs.show_lyrics,
                    );
                    self.has_cover = true;
                    self.target_palette = pal;
                    self.dirty = true;
                }
                BgResult::Lyrics { gen, result } if gen == self.fetch_gen => {
                    self.lyrics = result;
                    self.lyrics_ver += 1;
                    self.renderer.invalidate_lyrics();
                    self.lyrics_loading = false;
                    self.dirty = true;
                }
                BgResult::RecheckFileArt { gen, url } if gen == self.fetch_gen => {
                    let new_sig = art_signature(&url);
                    if new_sig != self.current_art_sig || !self.has_cover {
                        self.current_art_sig = new_sig;
                        self.spawn_art_url(gen, url);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn advance_animations(&mut self) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        self.last_frame = now;

        if self.palette.max_diff(self.target_palette) > 0.002 {
            self.palette = self
                .palette
                .lerp(self.target_palette, 1.0 - (-7.5 * dt).exp());
            self.dirty = true;
        } else if self.palette.max_diff(self.target_palette) > 0.0 {
            self.palette = self.target_palette;
            self.dirty = true;
        }

        if self.show_volume_slider
            && !self.dragging_volume
            && self.hover_id != Some("volume")
            && self.hover_id != Some("vol_bar")
            && now >= self.volume_hide_at
        {
            self.show_volume_slider = false;
            self.dirty = true;
        }

        if self.lyric_manual_offset != 0.0 && now >= self.lyric_manual_until {
            self.lyric_manual_offset *= (-8.0 * dt).exp();
            if self.lyric_manual_offset.abs() < 0.5 {
                self.lyric_manual_offset = 0.0;
            }
            self.dirty = true;
        }

        if (self.lyric_target_scroll_y - self.lyric_scroll_y).abs() > 0.5 {
            self.dirty = true;
        }
    }

    pub fn next_timeout_ms(&self) -> Option<u64> {
        let now = Instant::now();
        if self.palette.max_diff(self.target_palette) > 0.002
            || (self.lyric_target_scroll_y - self.lyric_scroll_y).abs() > 0.5
            || (self.lyric_manual_offset != 0.0 && now >= self.lyric_manual_until)
        {
            Some(33)
        } else if (self.show_volume_slider && !self.dragging_volume)
            || self.lyric_manual_offset != 0.0
        {
            Some(250)
        } else if self.player_state.is_playing() {
            if self.prefs.show_lyrics && self.lyrics.as_ref().is_some_and(|l| l.synced) {
                Some(160)
            } else {
                Some(450)
            }
        } else {
            None
        }
    }

    pub fn render_if_dirty(&mut self) -> Option<Pixmap> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        let mut ui = UiInput {
            state: &self.player_state,
            prefs: &self.prefs,
            favorites: &self.favorites,
            palette: self.palette,
            lyrics: self.lyrics.as_ref(),
            lyrics_ver: self.lyrics_ver,
            lyrics_loading: self.lyrics_loading,
            hover_id: self.hover_id,
            resizing: self.resizing,
            hover_resize: self.hover_resize.is_some(),
            scrubbing: self.scrubbing,
            scrub_fraction: self.scrub_fraction,
            show_volume_slider: self.show_volume_slider,
            lyric_scroll_y: &mut self.lyric_scroll_y,
            lyric_target_scroll_y: &mut self.lyric_target_scroll_y,
            lyric_manual_offset: self.lyric_manual_offset,
            menu: &self.menu,
        };
        self.renderer.render(&mut ui)
    }

    pub fn on_pointer_leave(&mut self) -> Vec<AppAction> {
        let mut out = Vec::new();
        if !self.scrubbing
            && !self.dragging_volume
            && !self.resizing
            && (self.hover_id.is_some()
                || self.hover_resize.is_some()
                || self.menu.hovered.is_some())
        {
            self.hover_id = None;
            self.hover_resize = None;
            self.menu.hovered = None;
            out.push(AppAction::SetCursor(CursorKind::Default));
            self.dirty = true;
        }
        out
    }

    pub fn on_pointer_move(&mut self, px: f32, py: f32) -> Vec<AppAction> {
        let mut out = Vec::new();
        if self.scrubbing {
            if let Some(r) = self.renderer.hitboxes.get("progress") {
                self.scrub_fraction =
                    f64::from(((px - (r.x + 4.0)) / (r.w - 8.0).max(1.0)).clamp(0.0, 1.0));
                self.dirty = true;
            }
            return out;
        }
        if self.dragging_volume {
            if let Some(r) = self.renderer.hitboxes.get("vol_bar") {
                let frac = f64::from(((px - (r.x + 10.0)) / (r.w - 20.0).max(1.0)).clamp(0.0, 1.0));
                let _ = self.media.cmd_tx.send(MediaCmd::SetVolume(frac));
                self.volume_hide_at = Instant::now() + Duration::from_millis(2500);
                self.dirty = true;
            }
            return out;
        }
        if self.menu.open {
            let new_h = self
                .renderer
                .menu_item_rects
                .iter()
                .position(|(r, _)| r.contains(px, py));
            if new_h != self.menu.hovered {
                self.menu.hovered = new_h;
                out.push(AppAction::SetCursor(if new_h.is_some() {
                    CursorKind::Pointer
                } else {
                    CursorKind::Default
                }));
                self.dirty = true;
            }
            return out;
        }

        let rdir = self.resize_hit_test(px, py);
        let hid = if rdir.is_some() {
            None
        } else {
            self.hit_test(px, py)
        };
        if hid != self.hover_id || rdir != self.hover_resize {
            self.hover_id = hid;
            self.hover_resize = rdir;
            let cur = if let Some(d) = rdir {
                d.cursor()
            } else if hid.is_some_and(|h| h != "lyrics_area") {
                CursorKind::Pointer
            } else {
                CursorKind::Default
            };
            out.push(AppAction::SetCursor(cur));
            self.dirty = true;
        }
        out
    }

    pub fn on_pointer_down(&mut self, px: f32, py: f32, right_click: bool) -> Vec<AppAction> {
        let mut out = Vec::new();
        if right_click {
            self.menu.open = true;
            self.menu.x = px;
            self.menu.y = py;
            self.menu.hovered = None;
            self.menu.items = vec![
                (
                    "Always on Top".into(),
                    Some(self.prefs.always_on_top),
                    MenuAction::ToggleTop,
                ),
                (
                    "All Workspaces".into(),
                    Some(self.prefs.sticky),
                    MenuAction::ToggleSticky,
                ),
                (
                    "Synced Lyrics".into(),
                    Some(self.prefs.show_lyrics),
                    MenuAction::ToggleLyrics,
                ),
                ("Size: Small (80%)".into(), None, MenuAction::SizeSmall),
                ("Size: Default".into(), None, MenuAction::SizeDefault),
                ("Size: Large (125%)".into(), None, MenuAction::SizeLarge),
                ("Size: XL (150%)".into(), None, MenuAction::SizeXL),
                ("Open Spotify".into(), None, MenuAction::OpenSpotify),
                ("Quit Widget".into(), None, MenuAction::Quit),
            ];
            self.dirty = true;
            return out;
        }

        if self.menu.open {
            let clicked = self
                .renderer
                .menu_item_rects
                .iter()
                .find(|(r, _)| r.contains(px, py))
                .map(|(_, act)| *act);
            self.menu.open = false;
            self.menu.hovered = None;
            self.dirty = true;
            if let Some(act) = clicked {
                self.handle_menu_action(act, &mut out);
            }
            return out;
        }

        if let Some(rdir) = self.resize_hit_test(px, py) {
            out.push(AppAction::SetCursor(rdir.cursor()));
            out.push(AppAction::StartResizeWindow(rdir));
            return out;
        }

        match self.hit_test(px, py) {
            Some("pin") => {
                self.prefs.always_on_top = !self.prefs.always_on_top;
                self.prefs.save();
                out.push(AppAction::SetAlwaysOnTop(self.prefs.always_on_top));
                self.dirty = true;
            }
            Some("volume") => {
                self.show_volume_slider = !self.show_volume_slider;
                self.volume_hide_at = Instant::now() + Duration::from_secs(3);
                self.dirty = true;
            }
            Some("vol_bar") => {
                self.dragging_volume = true;
                if let Some(r) = self.renderer.hitboxes.get("vol_bar") {
                    let frac =
                        f64::from(((px - (r.x + 10.0)) / (r.w - 20.0).max(1.0)).clamp(0.0, 1.0));
                    let _ = self.media.cmd_tx.send(MediaCmd::SetVolume(frac));
                }
                self.volume_hide_at = Instant::now() + Duration::from_secs(3);
                self.dirty = true;
            }
            Some("heart") => {
                let key = self.player_state.track.key();
                if !key.is_empty() {
                    if !self.favorites.remove(&key) {
                        self.favorites.insert(key);
                    }
                    save_favorites(&self.favorites);
                    self.dirty = true;
                }
            }
            Some("prev") => {
                let _ = self.media.cmd_tx.send(MediaCmd::Previous);
            }
            Some("next") => {
                let _ = self.media.cmd_tx.send(MediaCmd::Next);
            }
            Some("play") => {
                let _ = self.media.cmd_tx.send(MediaCmd::PlayPause);
            }
            Some("shuffle") => {
                let _ = self.media.cmd_tx.send(MediaCmd::ToggleShuffle);
            }
            Some("repeat") => {
                let _ = self.media.cmd_tx.send(MediaCmd::CycleLoop);
            }
            Some("mic") => {
                self.prefs.show_lyrics = !self.prefs.show_lyrics;
                self.rebuild_cover(false);
                self.prefs.save();
                let (w, h) = self.win_size();
                out.push(AppAction::ResizeWindow { w, h });
                self.dirty = true;
            }
            Some("launch_spotify") => launch_spotify(),
            Some("progress") => {
                self.scrubbing = true;
                if let Some(r) = self.renderer.hitboxes.get("progress") {
                    self.scrub_fraction =
                        f64::from(((px - (r.x + 4.0)) / (r.w - 8.0).max(1.0)).clamp(0.0, 1.0));
                }
                self.dirty = true;
            }
            Some("lyrics_area") => {
                let mut jumped = false;
                if self.lyrics.as_ref().is_some_and(|l| l.synced) {
                    for &(y0, y1, ts) in &self.renderer.lyric_line_rects {
                        if py >= y0 && py <= y1 {
                            let dur = self.player_state.track.duration_sec();
                            if dur > 0.0 {
                                let _ = self.media.cmd_tx.send(MediaCmd::SeekFraction(ts / dur));
                                self.lyric_manual_offset = 0.0;
                                jumped = true;
                                self.dirty = true;
                            }
                            break;
                        }
                    }
                }
                if !jumped {
                    out.push(AppAction::StartDragWindow);
                }
            }
            _ => {
                out.push(AppAction::StartDragWindow);
            }
        }
        out
    }

    pub fn on_pointer_up(&mut self) {
        if self.scrubbing {
            self.scrubbing = false;
            let _ = self
                .media
                .cmd_tx
                .send(MediaCmd::SeekFraction(self.scrub_fraction));
            self.dirty = true;
        }
        if self.dragging_volume {
            self.dragging_volume = false;
            self.volume_hide_at = Instant::now() + Duration::from_secs(2);
        }
    }

    pub fn on_scroll(&mut self, px: f32, py: f32, delta_y: f32) {
        // delta_y > 0 means wheel scrolled up
        let dir = if delta_y > 0.0 { -1.0f32 } else { 1.0f32 };
        if self.hit_test(px, py) == Some("lyrics_area")
            && self.lyrics.as_ref().is_some_and(|l| !l.lines.is_empty())
        {
            self.lyric_manual_offset += dir * 26.0;
            self.lyric_manual_until = Instant::now() + Duration::from_secs(3);
        } else {
            let _ = self
                .media
                .cmd_tx
                .send(MediaCmd::AdjustVolume(f64::from(-dir * 0.05)));
            self.show_volume_slider = true;
            self.volume_hide_at = Instant::now() + Duration::from_secs(2);
        }
        self.dirty = true;
    }

    pub fn on_key(&mut self, key: AppKey) -> Vec<AppAction> {
        let mut out = Vec::new();
        match key {
            AppKey::Escape | AppKey::Quit => {
                if self.menu.open {
                    self.menu.open = false;
                    self.dirty = true;
                } else {
                    out.push(AppAction::Quit);
                }
            }
            AppKey::Space => {
                let _ = self.media.cmd_tx.send(MediaCmd::PlayPause);
            }
            AppKey::Right => {
                let dur = self.player_state.track.duration_sec();
                if dur > 0.0 {
                    let _ = self.media.cmd_tx.send(MediaCmd::SeekFraction(
                        (self.player_state.current_position_sec() + 5.0) / dur,
                    ));
                }
            }
            AppKey::Left => {
                let dur = self.player_state.track.duration_sec();
                if dur > 0.0 {
                    let _ = self.media.cmd_tx.send(MediaCmd::SeekFraction(
                        (self.player_state.current_position_sec() - 5.0) / dur,
                    ));
                }
            }
            AppKey::Next => {
                let _ = self.media.cmd_tx.send(MediaCmd::Next);
            }
            AppKey::Prev => {
                let _ = self.media.cmd_tx.send(MediaCmd::Previous);
            }
            AppKey::Up => {
                let _ = self.media.cmd_tx.send(MediaCmd::AdjustVolume(0.05));
                self.show_volume_slider = true;
                self.volume_hide_at = Instant::now() + Duration::from_secs(2);
                self.dirty = true;
            }
            AppKey::Down => {
                let _ = self.media.cmd_tx.send(MediaCmd::AdjustVolume(-0.05));
                self.show_volume_slider = true;
                self.volume_hide_at = Instant::now() + Duration::from_secs(2);
                self.dirty = true;
            }
            AppKey::ToggleLyrics => {
                self.prefs.show_lyrics = !self.prefs.show_lyrics;
                self.rebuild_cover(false);
                self.prefs.save();
                let (w, h) = self.win_size();
                out.push(AppAction::ResizeWindow { w, h });
                self.dirty = true;
            }
            AppKey::ScaleUp => self.scale_by(1.08, &mut out),
            AppKey::ScaleDown => self.scale_by(1.0 / 1.08, &mut out),
            AppKey::ScaleReset => {
                self.apply_preset(1.0, &mut out);
            }
        }
        out
    }

    fn handle_menu_action(&mut self, act: MenuAction, out: &mut Vec<AppAction>) {
        match act {
            MenuAction::ToggleTop => {
                self.prefs.always_on_top = !self.prefs.always_on_top;
                self.prefs.save();
                out.push(AppAction::SetAlwaysOnTop(self.prefs.always_on_top));
            }
            MenuAction::ToggleSticky => {
                self.prefs.sticky = !self.prefs.sticky;
                self.prefs.save();
                out.push(AppAction::SetSticky(self.prefs.sticky));
            }
            MenuAction::ToggleLyrics => {
                self.prefs.show_lyrics = !self.prefs.show_lyrics;
                self.rebuild_cover(false);
                self.prefs.save();
                let (w, h) = self.win_size();
                out.push(AppAction::ResizeWindow { w, h });
            }
            MenuAction::SizeSmall => self.apply_preset(0.80, out),
            MenuAction::SizeDefault => self.apply_preset(1.0, out),
            MenuAction::SizeLarge => self.apply_preset(1.25, out),
            MenuAction::SizeXL => self.apply_preset(1.50, out),
            MenuAction::OpenSpotify => launch_spotify(),
            MenuAction::Quit => out.push(AppAction::Quit),
        }
    }

    fn scale_by(&mut self, factor: f32, out: &mut Vec<AppAction>) {
        if self.prefs.show_lyrics {
            self.prefs.card_w_full = (self.prefs.card_w_full as f32 * factor).round() as i32;
        } else {
            self.prefs.card_w_compact = (self.prefs.card_w_compact as f32 * factor).round() as i32;
        }
        self.prefs.card_h = (self.prefs.card_h as f32 * factor).round() as i32;
        self.prefs.clamp();
        self.rebuild_cover(false);
        self.prefs.save();
        let (w, h) = self.win_size();
        out.push(AppAction::ResizeWindow { w, h });
        self.dirty = true;
    }

    fn apply_preset(&mut self, factor: f32, out: &mut Vec<AppAction>) {
        self.prefs.card_w_full = (DEFAULT_CARD_W_FULL as f32 * factor).round() as i32;
        self.prefs.card_w_compact = (DEFAULT_CARD_W_COMPACT as f32 * factor).round() as i32;
        self.prefs.card_h = (DEFAULT_CARD_H as f32 * factor).round() as i32;
        self.prefs.clamp();
        self.rebuild_cover(false);
        self.prefs.save();
        let (w, h) = self.win_size();
        out.push(AppAction::ResizeWindow { w, h });
        self.dirty = true;
    }

    fn resize_hit_test(&self, x: f32, y: f32) -> Option<ResizeDir> {
        let ox = SHADOW_PAD as f32;
        let oy = SHADOW_PAD as f32;
        let cw = self.card_w() as f32;
        let ch = self.prefs.card_h as f32;
        let lx = x - ox;
        let ly = y - oy;
        if lx < -6.0 || lx > cw + 6.0 || ly < -6.0 || ly > ch + 6.0 {
            return None;
        }
        if lx >= cw - RESIZE_CORNER && ly >= ch - RESIZE_CORNER {
            return Some(ResizeDir::Se);
        }
        if lx <= RESIZE_CORNER - 4.0 && ly <= RESIZE_CORNER - 4.0 {
            return Some(ResizeDir::Nw);
        }
        if lx >= cw - (RESIZE_CORNER - 4.0) && ly <= RESIZE_CORNER - 4.0 {
            return Some(ResizeDir::Ne);
        }
        if lx <= RESIZE_CORNER - 4.0 && ly >= ch - (RESIZE_CORNER - 4.0) {
            return Some(ResizeDir::Sw);
        }
        if lx >= cw - RESIZE_EDGE {
            return Some(ResizeDir::E);
        }
        if lx <= RESIZE_EDGE - 2.0 {
            return Some(ResizeDir::W);
        }
        if ly >= ch - RESIZE_EDGE {
            return Some(ResizeDir::S);
        }
        if ly <= RESIZE_EDGE - 2.0 {
            return Some(ResizeDir::N);
        }
        None
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<&'static str> {
        const PRIORITY: &[&str] = &[
            "vol_bar",
            "pin",
            "volume",
            "heart",
            "prev",
            "next",
            "progress",
            "play",
            "shuffle",
            "repeat",
            "mic",
            "launch_spotify",
            "lyrics_area",
        ];
        for &id in PRIORITY {
            if let Some(r) = self.renderer.hitboxes.get(id) {
                if r.contains(x, y) {
                    return Some(id);
                }
            }
        }
        None
    }

    fn spawn_art_url(&self, gen: u64, url: String) {
        let tx = self.bg_tx.clone();
        let waker = Arc::clone(&self.waker);
        thread::spawn(move || {
            if let Some(img) = load_cover_image(&url) {
                let pal = extract_palette(&img);
                let thumb = img.thumbnail(420, 420);
                let _ = tx.send(BgResult::Art {
                    gen,
                    img: thumb,
                    palette: pal,
                });
                waker();
            }
        });
    }

    fn spawn_art_bytes(&self, gen: u64, bytes: Vec<u8>) {
        let tx = self.bg_tx.clone();
        let waker = Arc::clone(&self.waker);
        thread::spawn(move || {
            if let Ok(img) = image::load_from_memory(&bytes) {
                let pal = extract_palette(&img);
                let thumb = img.thumbnail(420, 420);
                let _ = tx.send(BgResult::Art {
                    gen,
                    img: thumb,
                    palette: pal,
                });
                waker();
            }
        });
    }

    fn spawn_lyrics(&self, gen: u64, artist: String, title: String, album: String, dur: f64) {
        let tx = self.bg_tx.clone();
        let waker = Arc::clone(&self.waker);
        thread::spawn(move || {
            let result = fetch_lyrics(&artist, &title, &album, dur);
            let _ = tx.send(BgResult::Lyrics { gen, result });
            waker();
        });
    }
}

fn art_signature(art_url: &str) -> (String, u128) {
    if let Some(rest) = art_url.strip_prefix("file://") {
        let decoded = url::Url::parse(art_url)
            .ok()
            .and_then(|u| u.to_file_path().ok())
            .unwrap_or_else(|| PathBuf::from(rest));
        let mtime = std::fs::metadata(&decoded)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        return (art_url.to_string(), mtime);
    }
    (art_url.to_string(), 0)
}

fn load_cover_image(art_url: &str) -> Option<DynamicImage> {
    if let Some(rest) = art_url.strip_prefix("file://") {
        let path = url::Url::parse(art_url)
            .ok()
            .and_then(|u| u.to_file_path().ok())
            .unwrap_or_else(|| PathBuf::from(rest));
        for attempt in 0..3 {
            if let Ok(bytes) = std::fs::read(&path) {
                if !bytes.is_empty() {
                    if let Ok(img) = image::load_from_memory(&bytes) {
                        return Some(img);
                    }
                }
            }
            if attempt < 2 {
                thread::sleep(Duration::from_millis(180));
            }
        }
        return None;
    }

    let key = fnv1a_hex(art_url);
    let cached = cache_dir().map(|d| d.join("art").join(format!("{key}.img")));
    if let Some(ref p) = cached {
        if let Ok(bytes) = std::fs::read(p) {
            if let Ok(img) = image::load_from_memory(&bytes) {
                return Some(img);
            }
        }
    }

    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut resp = agent
        .get(art_url)
        .header("User-Agent", "spidget/0.2")
        .call()
        .ok()?;
    let bytes = resp.body_mut().read_to_vec().ok()?;
    if let Some(ref p) = cached {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, &bytes);
    }
    image::load_from_memory(&bytes).ok()
}

fn launch_spotify() {
    #[cfg(target_os = "linux")]
    {
        if Command::new("spotify")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_err()
        {
            let _ = Command::new("flatpak")
                .args(["run", "com.spotify.Client"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open")
            .args(["-a", "Spotify"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", "spotify:"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

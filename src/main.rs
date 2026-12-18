mod colors;
mod lyrics;
mod mpris;
mod render;
mod state;
mod text;

use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use image::DynamicImage;
use x11rb::connection::Connection;
use x11rb::cursor::Handle as CursorHandle;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ColormapAlloc,
    ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask, Gravity,
    ImageFormat, PropMode, VisualClass, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::resource_manager::new_from_default;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::colors::{extract_palette, Palette};
use crate::lyrics::{fetch_lyrics, LyricsResult};
use crate::mpris::{spawn_mpris, MprisCmd};
use crate::render::{rgba_to_bgra, MenuAction, MenuState, Renderer, UiInput};
use crate::state::{
    cache_dir, fnv1a_hex, load_favorites, save_favorites, PlayerState, Prefs, DEFAULT_CARD_H,
    DEFAULT_CARD_W_COMPACT, DEFAULT_CARD_W_FULL, MAX_CARD_H, MAX_CARD_W_COMPACT, MAX_CARD_W_FULL,
    MIN_CARD_H, MIN_CARD_W_COMPACT, MIN_CARD_W_FULL, SHADOW_PAD,
};

const RESIZE_EDGE: f32 = 10.0;
const RESIZE_CORNER: f32 = 18.0;

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

const POLLIN: i16 = 0x0001;

extern "C" {
    fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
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

struct Atoms {
    wm_protocols: Atom,
    wm_delete_window: Atom,
    motif_wm_hints: Atom,
    net_wm_name: Atom,
    utf8_string: Atom,
    net_wm_state: Atom,
    net_wm_state_above: Atom,
    net_wm_state_sticky: Atom,
    net_wm_state_skip_taskbar: Atom,
    net_wm_state_skip_pager: Atom,
}

impl Atoms {
    fn intern(conn: &RustConnection) -> Result<Self> {
        let get =
            |name: &[u8]| -> Result<Atom> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        Ok(Self {
            wm_protocols: get(b"WM_PROTOCOLS")?,
            wm_delete_window: get(b"WM_DELETE_WINDOW")?,
            motif_wm_hints: get(b"_MOTIF_WM_HINTS")?,
            net_wm_name: get(b"_NET_WM_NAME")?,
            utf8_string: get(b"UTF8_STRING")?,
            net_wm_state: get(b"_NET_WM_STATE")?,
            net_wm_state_above: get(b"_NET_WM_STATE_ABOVE")?,
            net_wm_state_sticky: get(b"_NET_WM_STATE_STICKY")?,
            net_wm_state_skip_taskbar: get(b"_NET_WM_STATE_SKIP_TASKBAR")?,
            net_wm_state_skip_pager: get(b"_NET_WM_STATE_SKIP_PAGER")?,
        })
    }
}

struct Cursors {
    default: u32,
    pointer: u32,
    ew: u32,
    ns: u32,
    nwse: u32,
    nesw: u32,
}

impl Cursors {
    fn load(conn: &RustConnection, screen_num: usize) -> Self {
        let db = new_from_default(conn).ok();
        let handle = db
            .as_ref()
            .and_then(|d| CursorHandle::new(conn, screen_num, d).ok())
            .and_then(|cookie| cookie.reply().ok());
        let load_one = |name: &str| -> u32 {
            handle
                .as_ref()
                .and_then(|h| h.load_cursor(conn, name).ok())
                .unwrap_or(0)
        };
        Self {
            default: load_one("left_ptr"),
            pointer: load_one("hand2"),
            ew: load_one("sb_h_double_arrow"),
            ns: load_one("sb_v_double_arrow"),
            nwse: load_one("bottom_right_corner"),
            nesw: load_one("bottom_left_corner"),
        }
    }

    fn for_resize(&self, dir: &str) -> u32 {
        match dir {
            "e" | "w" => self.ew,
            "n" | "s" => self.ns,
            "nw" | "se" => self.nwse,
            "ne" | "sw" => self.nesw,
            _ => self.default,
        }
    }
}

fn find_argb_visual(screen: &x11rb::protocol::xproto::Screen) -> Option<(u8, u32)> {
    for depth in &screen.allowed_depths {
        if depth.depth == 32 {
            for vis in &depth.visuals {
                if vis.class == VisualClass::TRUE_COLOR {
                    return Some((32, vis.visual_id));
                }
            }
        }
    }
    None
}

fn set_ewmh_state(
    conn: &RustConnection,
    root: u32,
    win: u32,
    atoms: &Atoms,
    state_atom: Atom,
    enable: bool,
) {
    let action = if enable { 1u32 } else { 0u32 };
    let ev = ClientMessageEvent::new(32, win, atoms.net_wm_state, [action, state_atom, 0, 1, 0]);
    let _ = conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ev,
    );
}

fn card_w(prefs: &Prefs) -> i32 {
    if prefs.show_lyrics {
        prefs.card_w_full
    } else {
        prefs.card_w_compact
    }
}

fn win_size(prefs: &Prefs) -> (u16, u16) {
    (
        (card_w(prefs) + SHADOW_PAD * 2) as u16,
        (prefs.card_h + SHADOW_PAD * 2) as u16,
    )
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
        .header("User-Agent", "spidget/0.1")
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

fn resize_hit_test(prefs: &Prefs, x: f32, y: f32) -> Option<&'static str> {
    let ox = SHADOW_PAD as f32;
    let oy = SHADOW_PAD as f32;
    let cw = card_w(prefs) as f32;
    let ch = prefs.card_h as f32;

    let lx = x - ox;
    let ly = y - oy;
    if lx < -6.0 || lx > cw + 6.0 || ly < -6.0 || ly > ch + 6.0 {
        return None;
    }
    if lx >= cw - RESIZE_CORNER && ly >= ch - RESIZE_CORNER {
        return Some("se");
    }
    if lx <= RESIZE_CORNER - 4.0 && ly <= RESIZE_CORNER - 4.0 {
        return Some("nw");
    }
    if lx >= cw - (RESIZE_CORNER - 4.0) && ly <= RESIZE_CORNER - 4.0 {
        return Some("ne");
    }
    if lx <= RESIZE_CORNER - 4.0 && ly >= ch - (RESIZE_CORNER - 4.0) {
        return Some("sw");
    }
    if lx >= cw - RESIZE_EDGE {
        return Some("e");
    }
    if lx <= RESIZE_EDGE - 2.0 {
        return Some("w");
    }
    if ly >= ch - RESIZE_EDGE {
        return Some("s");
    }
    if ly <= RESIZE_EDGE - 2.0 {
        return Some("n");
    }
    None
}

fn hit_test(renderer: &Renderer, x: f32, y: f32) -> Option<&'static str> {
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
        if let Some(r) = renderer.hitboxes.get(id) {
            if r.contains(x, y) {
                return Some(id);
            }
        }
    }
    None
}

struct BackBuffer {
    win: u32,
    gc: u32,
    depth: u8,
    pixmap: u32,
    width: u16,
    height: u16,
}

impl BackBuffer {
    fn new(win: u32, gc: u32, depth: u8) -> Self {
        Self {
            win,
            gc,
            depth,
            pixmap: 0,
            width: 0,
            height: 0,
        }
    }

    fn present(&mut self, conn: &RustConnection, width: u16, height: u16, bgra: &[u8]) {
        if width == 0 || height == 0 || bgra.len() != (width as usize) * (height as usize) * 4 {
            return;
        }
        if self.pixmap == 0 || self.width != width || self.height != height {
            if self.pixmap != 0 {
                let _ = conn.free_pixmap(self.pixmap);
            }
            if let Ok(pm) = conn.generate_id() {
                if conn
                    .create_pixmap(self.depth, pm, self.win, width, height)
                    .is_ok()
                {
                    self.pixmap = pm;
                    self.width = width;
                    self.height = height;
                } else {
                    self.pixmap = 0;
                    return;
                }
            } else {
                return;
            }
        }

        let stride = (width as usize) * 4;
        let strip_rows = 64usize;
        let mut y = 0usize;
        while y < height as usize {
            let rows = strip_rows.min(height as usize - y);
            let start = y * stride;
            let end = (y + rows) * stride;
            let _ = conn.put_image(
                ImageFormat::Z_PIXMAP,
                self.pixmap,
                self.gc,
                width,
                rows as u16,
                0,
                y as i16,
                0,
                self.depth,
                &bgra[start..end],
            );
            y += rows;
        }
        let _ = conn.copy_area(self.pixmap, self.win, self.gc, 0, 0, 0, 0, width, height);
        let _ = conn.flush();
    }

    fn free(&mut self, conn: &RustConnection) {
        if self.pixmap != 0 {
            let _ = conn.free_pixmap(self.pixmap);
            self.pixmap = 0;
        }
    }
}

fn query_root_pos(conn: &RustConnection, win: u32, root: u32) -> Option<(i32, i32)> {
    let reply = conn
        .translate_coordinates(win, root, 0, 0)
        .ok()?
        .reply()
        .ok()?;
    Some((i32::from(reply.dst_x), i32::from(reply.dst_y)))
}

fn launch_spotify() {
    let _ = Command::new("flatpak")
        .args(["run", "com.spotify.Client"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn main() -> Result<()> {
    let (conn, screen_num) = RustConnection::connect(None).context("connect to X11 display")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let (depth, visual_id) = find_argb_visual(screen).ok_or_else(|| {
        anyhow!("No 32-bit ARGB TrueColor visual available (compositor required)")
    })?;

    let atoms = Atoms::intern(&conn)?;
    let cursors = Cursors::load(&conn, screen_num);

    let mut prefs = Prefs::load();
    let mut favorites: HashSet<String> = load_favorites();
    let (mut win_w, mut win_h) = win_size(&prefs);

    let mut win_x = prefs
        .x
        .unwrap_or_else(|| (screen.width_in_pixels as i32) - (win_w as i32) - 28);
    let mut win_y = prefs.y.unwrap_or(52);

    // Create 32-bit ARGB colormap + window
    let colormap = conn.generate_id()?;
    conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual_id)?;

    let win = conn.generate_id()?;
    let win_aux = CreateWindowAux::new()
        .background_pixel(0)
        .border_pixel(0)
        .bit_gravity(Gravity::STATIC)
        .win_gravity(Gravity::STATIC)
        .colormap(colormap)
        .cursor(cursors.default)
        .event_mask(
            EventMask::EXPOSURE
                | EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::POINTER_MOTION
                | EventMask::LEAVE_WINDOW
                | EventMask::KEY_PRESS
                | EventMask::STRUCTURE_NOTIFY,
        );

    conn.create_window(
        depth,
        win,
        root,
        win_x as i16,
        win_y as i16,
        win_w,
        win_h,
        0,
        WindowClass::INPUT_OUTPUT,
        visual_id,
        &win_aux,
    )?;

    // Frameless via _MOTIF_WM_HINTS (flags = 2 [decorations], decorations = 0)
    let motif_hints: [u32; 5] = [2, 0, 0, 0, 0];
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.motif_wm_hints,
        atoms.motif_wm_hints,
        &motif_hints,
    )?;

    conn.change_property8(
        PropMode::REPLACE,
        win,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        b"Spidget",
    )?;
    conn.change_property8(
        PropMode::REPLACE,
        win,
        atoms.net_wm_name,
        atoms.utf8_string,
        b"Spidget",
    )?;
    conn.change_property8(
        PropMode::REPLACE,
        win,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"spidget\0Spidget\0",
    )?;

    // WM_DELETE_WINDOW
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.wm_protocols,
        AtomEnum::ATOM,
        &[atoms.wm_delete_window],
    )?;

    // Initial EWMH states
    let mut init_states = vec![
        atoms.net_wm_state_skip_taskbar,
        atoms.net_wm_state_skip_pager,
    ];
    if prefs.always_on_top {
        init_states.push(atoms.net_wm_state_above);
    }
    if prefs.sticky {
        init_states.push(atoms.net_wm_state_sticky);
    }
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.net_wm_state,
        AtomEnum::ATOM,
        &init_states,
    )?;

    let gc = conn.generate_id()?;
    conn.create_gc(gc, win, &CreateGCAux::new())?;

    conn.map_window(win)?;
    conn.configure_window(win, &ConfigureWindowAux::new().x(win_x).y(win_y))?;
    conn.flush()?;

    // Wake pipe so background threads (MPRIS / art / lyrics) wake poll() instantly
    let (mut wake_rx, wake_tx) = UnixStream::pair()?;
    wake_rx.set_nonblocking(true)?;
    wake_tx.set_nonblocking(true)?;
    let wake_tx = Arc::new(Mutex::new(wake_tx));
    let make_waker = |tx: &Arc<Mutex<UnixStream>>| -> Box<dyn Fn() + Send + Sync> {
        let tx = Arc::clone(tx);
        Box::new(move || {
            if let Ok(mut s) = tx.lock() {
                let _ = s.write(&[1u8]);
            }
        })
    };

    let mpris = spawn_mpris(make_waker(&wake_tx));
    let (bg_tx, bg_rx): (Sender<BgResult>, Receiver<BgResult>) = mpsc::channel();

    let mut renderer = Renderer::new()?;
    let mut bgra_buf: Vec<u8> = Vec::new();
    let mut back_buf = BackBuffer::new(win, gc, depth);

    // App state
    let mut player_state = PlayerState::default();
    let mut palette = Palette::default();
    let mut target_palette = Palette::default();
    let mut lyrics: Option<LyricsResult> = None;
    let mut lyrics_ver: u64 = 0;
    let mut lyrics_loading = false;
    let mut fetch_gen: u64 = 0;
    let mut current_track_key = String::new();
    let mut current_art_sig: (String, u128) = (String::new(), 0);
    let mut has_cover = false;

    let mut lyric_scroll_y: f32 = 0.0;
    let mut lyric_target_scroll_y: f32 = 0.0;
    let mut lyric_manual_offset: f32 = 0.0;
    let mut lyric_manual_until = Instant::now();

    let mut hover_id: Option<&'static str> = None;
    let mut hover_resize: Option<&'static str> = None;
    let mut active_cursor: u32 = cursors.default;

    let mut dragging_win = false;
    let mut drag_offset = (0i32, 0i32);
    let mut resizing_dir: Option<&'static str> = None;
    let mut resize_start_ptr = (0i32, 0i32);
    let mut resize_start_geom = (0i32, 0i32, 0i32, 0i32);

    let mut scrubbing = false;
    let mut scrub_fraction: f64 = 0.0;
    let mut show_volume_slider = false;
    let mut dragging_volume = false;
    let mut volume_hide_at = Instant::now();
    let mut menu = MenuState::default();

    let mut dirty = true;
    let mut last_frame = Instant::now();

    let x11_fd = conn.stream().as_raw_fd();
    let wake_fd = wake_rx.as_raw_fd();

    let spawn_art = |gen: u64, url: String, tx: Sender<BgResult>, waker: Arc<Mutex<UnixStream>>| {
        thread::spawn(move || {
            if let Some(img) = load_cover_image(&url) {
                let pal = extract_palette(&img);
                let thumb = img.thumbnail(420, 420);
                let _ = tx.send(BgResult::Art {
                    gen,
                    img: thumb,
                    palette: pal,
                });
                if let Ok(mut s) = waker.lock() {
                    let _ = s.write(&[1u8]);
                }
            }
        });
    };

    let spawn_lyrics = |gen: u64,
                        artist: String,
                        title: String,
                        album: String,
                        dur: f64,
                        tx: Sender<BgResult>,
                        waker: Arc<Mutex<UnixStream>>| {
        thread::spawn(move || {
            let res = fetch_lyrics(&artist, &title, &album, dur);
            let _ = tx.send(BgResult::Lyrics { gen, result: res });
            if let Ok(mut s) = waker.lock() {
                let _ = s.write(&[1u8]);
            }
        });
    };

    let set_cursor = |conn: &RustConnection, win: u32, cur: &mut u32, next: u32| {
        if *cur != next && next != 0 {
            *cur = next;
            let _ =
                conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().cursor(next));
            let _ = conn.flush();
        }
    };

    let apply_resize_window = |conn: &RustConnection,
                               win: u32,
                               prefs: &Prefs,
                               win_w: &mut u16,
                               win_h: &mut u16,
                               win_x: i32,
                               win_y: i32,
                               renderer: &mut Renderer,
                               rebuild_cover: bool| {
        let (nw, nh) = win_size(prefs);
        *win_w = nw;
        *win_h = nh;
        let _ = conn.configure_window(
            win,
            &ConfigureWindowAux::new()
                .x(win_x)
                .y(win_y)
                .width(u32::from(nw))
                .height(u32::from(nh)),
        );
        let _ = conn.flush();
        if rebuild_cover {
            let lw = if prefs.show_lyrics {
                (prefs.card_w_full as f32 * 0.50).ceil() as u32
            } else {
                prefs.card_w_compact as u32
            };
            renderer.rebuild_cover(lw, prefs.card_h as u32, prefs.show_lyrics, false);
        }
    };

    loop {
        // 1. Drain MPRIS updates
        while let Ok(upd) = mpris.update_rx.try_recv() {
            player_state = upd.state;
            dirty = true;

            if !player_state.connected || player_state.track.title.is_empty() {
                current_track_key.clear();
                current_art_sig = (String::new(), 0);
                has_cover = false;
                renderer.set_cover(None, 1, 1, prefs.show_lyrics);
                lyrics = None;
                lyrics_ver += 1;
                renderer.invalidate_lyrics();
                lyrics_loading = false;
                target_palette = Palette::default();
            } else {
                let t = player_state.track.clone();
                let key = t.key();
                let is_new = upd.track_changed || key != current_track_key;
                if is_new {
                    current_track_key = key;
                    fetch_gen += 1;
                    lyrics = None;
                    lyrics_ver += 1;
                    renderer.invalidate_lyrics();
                    lyrics_loading = true;
                    lyric_scroll_y = 0.0;
                    lyric_target_scroll_y = 0.0;
                    lyric_manual_offset = 0.0;
                    spawn_lyrics(
                        fetch_gen,
                        t.artist.clone(),
                        t.title.clone(),
                        t.album.clone(),
                        t.duration_sec(),
                        bg_tx.clone(),
                        Arc::clone(&wake_tx),
                    );
                }

                let sig = art_signature(&t.art_url);
                if !t.art_url.is_empty() && (is_new || sig != current_art_sig || !has_cover) {
                    current_art_sig = sig;
                    spawn_art(
                        fetch_gen,
                        t.art_url.clone(),
                        bg_tx.clone(),
                        Arc::clone(&wake_tx),
                    );
                    if is_new && t.art_url.starts_with("file://") {
                        let gen_snap = fetch_gen;
                        let url_snap = t.art_url.clone();
                        let tx = bg_tx.clone();
                        let waker = Arc::clone(&wake_tx);
                        thread::spawn(move || {
                            thread::sleep(Duration::from_millis(450));
                            let _ = tx.send(BgResult::RecheckFileArt {
                                gen: gen_snap,
                                url: url_snap,
                            });
                            if let Ok(mut s) = waker.lock() {
                                let _ = s.write(&[1u8]);
                            }
                        });
                    }
                }
            }
        }

        // 2. Drain background art/lyrics results
        while let Ok(res) = bg_rx.try_recv() {
            match res {
                BgResult::Art {
                    gen,
                    img,
                    palette: pal,
                } if gen == fetch_gen => {
                    let lw = if prefs.show_lyrics {
                        (prefs.card_w_full as f32 * 0.50).ceil() as u32
                    } else {
                        prefs.card_w_compact as u32
                    };
                    renderer.set_cover(Some(img), lw, prefs.card_h as u32, prefs.show_lyrics);
                    has_cover = true;
                    target_palette = pal;
                    dirty = true;
                }
                BgResult::Lyrics { gen, result } if gen == fetch_gen => {
                    lyrics = result;
                    lyrics_ver += 1;
                    renderer.invalidate_lyrics();
                    lyrics_loading = false;
                    dirty = true;
                }
                BgResult::RecheckFileArt { gen, url } if gen == fetch_gen => {
                    let new_sig = art_signature(&url);
                    if new_sig != current_art_sig || !has_cover {
                        current_art_sig = new_sig;
                        spawn_art(gen, url, bg_tx.clone(), Arc::clone(&wake_tx));
                    }
                }
                _ => {}
            }
        }

        // 3. Drain X11 events (coalescing MotionNotify so drag/resize stays butter-smooth!)
        let mut should_quit = false;
        let mut pending_events = Vec::new();
        while let Some(ev) = conn.poll_for_event()? {
            if matches!(ev, Event::MotionNotify(_))
                && pending_events
                    .last()
                    .is_some_and(|prev| matches!(prev, Event::MotionNotify(_)))
            {
                *pending_events.last_mut().unwrap() = ev;
            } else {
                pending_events.push(ev);
            }
        }
        for ev in pending_events {
            match ev {
                Event::Expose(_) => {
                    dirty = true;
                }
                Event::ConfigureNotify(_) => {
                    // Always redraw after WM finishes resizing/moving the window
                    dirty = true;
                }
                Event::ClientMessage(e) => {
                    if e.type_ == atoms.wm_protocols
                        && e.data.as_data32()[0] == atoms.wm_delete_window
                    {
                        should_quit = true;
                    }
                }
                Event::LeaveNotify(_) => {
                    if !scrubbing
                        && !dragging_volume
                        && resizing_dir.is_none()
                        && (hover_id.is_some() || hover_resize.is_some() || menu.hovered.is_some())
                    {
                        hover_id = None;
                        hover_resize = None;
                        menu.hovered = None;
                        set_cursor(&conn, win, &mut active_cursor, cursors.default);
                        dirty = true;
                    }
                }
                Event::MotionNotify(e) => {
                    let px = f32::from(e.event_x);
                    let py = f32::from(e.event_y);

                    if let Some(rdir) = resizing_dir {
                        let dx = i32::from(e.root_x) - resize_start_ptr.0;
                        let dy = i32::from(e.root_y) - resize_start_ptr.1;
                        let (sx, sy, sw, sh) = resize_start_geom;
                        let (min_w, max_w) = if prefs.show_lyrics {
                            (MIN_CARD_W_FULL, MAX_CARD_W_FULL)
                        } else {
                            (MIN_CARD_W_COMPACT, MAX_CARD_W_COMPACT)
                        };
                        let (mut nx, mut ny, mut nw, mut nh) = (sx, sy, sw, sh);
                        if rdir.contains('e') {
                            nw = (sw + dx).clamp(min_w, max_w);
                        }
                        if rdir.contains('s') {
                            nh = (sh + dy).clamp(MIN_CARD_H, MAX_CARD_H);
                        }
                        if rdir.contains('w') {
                            let clamped = (sw - dx).clamp(min_w, max_w);
                            nx = sx + (sw - clamped);
                            nw = clamped;
                        }
                        if rdir.contains('n') {
                            let clamped = (sh - dy).clamp(MIN_CARD_H, MAX_CARD_H);
                            ny = sy + (sh - clamped);
                            nh = clamped;
                        }
                        if prefs.show_lyrics {
                            prefs.card_w_full = nw;
                        } else {
                            prefs.card_w_compact = nw;
                        }
                        prefs.card_h = nh;
                        win_x = nx;
                        win_y = ny;
                        // Defer Lanczos3 cover rebuild until ButtonRelease; tiny-skia scales smoothly live!
                        apply_resize_window(
                            &conn,
                            win,
                            &prefs,
                            &mut win_w,
                            &mut win_h,
                            win_x,
                            win_y,
                            &mut renderer,
                            false,
                        );
                        dirty = true;
                        continue;
                    }

                    if dragging_win {
                        win_x = i32::from(e.root_x) - drag_offset.0;
                        win_y = i32::from(e.root_y) - drag_offset.1;
                        let _ = conn
                            .configure_window(win, &ConfigureWindowAux::new().x(win_x).y(win_y));
                        let _ = conn.flush();
                        continue;
                    }

                    if scrubbing {
                        if let Some(r) = renderer.hitboxes.get("progress") {
                            scrub_fraction = f64::from(
                                ((px - (r.x + 4.0)) / (r.w - 8.0).max(1.0)).clamp(0.0, 1.0),
                            );
                            dirty = true;
                        }
                        continue;
                    }

                    if dragging_volume {
                        if let Some(r) = renderer.hitboxes.get("vol_bar") {
                            let frac = f64::from(
                                ((px - (r.x + 10.0)) / (r.w - 20.0).max(1.0)).clamp(0.0, 1.0),
                            );
                            let _ = mpris.cmd_tx.send(MprisCmd::SetVolume(frac));
                            volume_hide_at = Instant::now() + Duration::from_millis(2500);
                            dirty = true;
                        }
                        continue;
                    }

                    if menu.open {
                        let new_h = renderer
                            .menu_item_rects
                            .iter()
                            .position(|(r, _)| r.contains(px, py));
                        if new_h != menu.hovered {
                            menu.hovered = new_h;
                            set_cursor(
                                &conn,
                                win,
                                &mut active_cursor,
                                if new_h.is_some() {
                                    cursors.pointer
                                } else {
                                    cursors.default
                                },
                            );
                            dirty = true;
                        }
                        continue;
                    }

                    let rdir = resize_hit_test(&prefs, px, py);
                    let hid = if rdir.is_some() {
                        None
                    } else {
                        hit_test(&renderer, px, py)
                    };
                    if hid != hover_id || rdir != hover_resize {
                        hover_id = hid;
                        hover_resize = rdir;
                        let cur = if let Some(d) = rdir {
                            cursors.for_resize(d)
                        } else if hid.is_some_and(|h| h != "lyrics_area") {
                            cursors.pointer
                        } else {
                            cursors.default
                        };
                        set_cursor(&conn, win, &mut active_cursor, cur);
                        dirty = true;
                    }
                }
                Event::ButtonPress(e) => {
                    let px = f32::from(e.event_x);
                    let py = f32::from(e.event_y);

                    // Scroll wheel (buttons 4 = up, 5 = down)
                    if e.detail == 4 || e.detail == 5 {
                        let dir = if e.detail == 4 { -1.0f32 } else { 1.0f32 };
                        if hit_test(&renderer, px, py) == Some("lyrics_area")
                            && lyrics.as_ref().is_some_and(|l| !l.lines.is_empty())
                        {
                            lyric_manual_offset += dir * 26.0;
                            lyric_manual_until = Instant::now() + Duration::from_secs(3);
                        } else {
                            let _ = mpris
                                .cmd_tx
                                .send(MprisCmd::AdjustVolume(f64::from(-dir * 0.05)));
                            show_volume_slider = true;
                            volume_hide_at = Instant::now() + Duration::from_secs(2);
                        }
                        dirty = true;
                        continue;
                    }

                    // Right click -> toggle sleek built-in context menu
                    if e.detail == 3 {
                        menu.open = true;
                        menu.x = px;
                        menu.y = py;
                        menu.hovered = None;
                        menu.items = vec![
                            (
                                "Always on Top".into(),
                                Some(prefs.always_on_top),
                                MenuAction::ToggleTop,
                            ),
                            (
                                "All Workspaces".into(),
                                Some(prefs.sticky),
                                MenuAction::ToggleSticky,
                            ),
                            (
                                "Synced Lyrics".into(),
                                Some(prefs.show_lyrics),
                                MenuAction::ToggleLyrics,
                            ),
                            ("Size: Small (80%)".into(), None, MenuAction::SizeSmall),
                            ("Size: Default".into(), None, MenuAction::SizeDefault),
                            ("Size: Large (125%)".into(), None, MenuAction::SizeLarge),
                            ("Size: XL (150%)".into(), None, MenuAction::SizeXL),
                            ("Open Spotify".into(), None, MenuAction::OpenSpotify),
                            ("Quit Widget".into(), None, MenuAction::Quit),
                        ];
                        dirty = true;
                        continue;
                    }

                    if e.detail != 1 {
                        continue;
                    }

                    // Handle menu click if open
                    if menu.open {
                        let clicked = renderer
                            .menu_item_rects
                            .iter()
                            .find(|(r, _)| r.contains(px, py))
                            .map(|(_, act)| *act);
                        menu.open = false;
                        menu.hovered = None;
                        dirty = true;
                        if let Some(act) = clicked {
                            match act {
                                MenuAction::ToggleTop => {
                                    prefs.always_on_top = !prefs.always_on_top;
                                    set_ewmh_state(
                                        &conn,
                                        root,
                                        win,
                                        &atoms,
                                        atoms.net_wm_state_above,
                                        prefs.always_on_top,
                                    );
                                    prefs.save();
                                }
                                MenuAction::ToggleSticky => {
                                    prefs.sticky = !prefs.sticky;
                                    set_ewmh_state(
                                        &conn,
                                        root,
                                        win,
                                        &atoms,
                                        atoms.net_wm_state_sticky,
                                        prefs.sticky,
                                    );
                                    prefs.save();
                                }
                                MenuAction::ToggleLyrics => {
                                    prefs.show_lyrics = !prefs.show_lyrics;
                                    apply_resize_window(
                                        &conn,
                                        win,
                                        &prefs,
                                        &mut win_w,
                                        &mut win_h,
                                        win_x,
                                        win_y,
                                        &mut renderer,
                                        true,
                                    );
                                    prefs.save();
                                }
                                MenuAction::SizeSmall
                                | MenuAction::SizeDefault
                                | MenuAction::SizeLarge
                                | MenuAction::SizeXL => {
                                    let f = match act {
                                        MenuAction::SizeSmall => 0.80f32,
                                        MenuAction::SizeDefault => 1.0,
                                        MenuAction::SizeLarge => 1.25,
                                        _ => 1.50,
                                    };
                                    prefs.card_w_full =
                                        (DEFAULT_CARD_W_FULL as f32 * f).round() as i32;
                                    prefs.card_w_compact =
                                        (DEFAULT_CARD_W_COMPACT as f32 * f).round() as i32;
                                    prefs.card_h = (DEFAULT_CARD_H as f32 * f).round() as i32;
                                    prefs.clamp();
                                    apply_resize_window(
                                        &conn,
                                        win,
                                        &prefs,
                                        &mut win_w,
                                        &mut win_h,
                                        win_x,
                                        win_y,
                                        &mut renderer,
                                        true,
                                    );
                                    prefs.save();
                                }
                                MenuAction::OpenSpotify => launch_spotify(),
                                MenuAction::Quit => should_quit = true,
                            }
                        }
                        continue;
                    }

                    // Edge/corner resize grab
                    if let Some(rdir) = resize_hit_test(&prefs, px, py) {
                        if let Some((rx, ry)) = query_root_pos(&conn, win, root) {
                            win_x = rx;
                            win_y = ry;
                        }
                        resizing_dir = Some(rdir);
                        resize_start_ptr = (i32::from(e.root_x), i32::from(e.root_y));
                        resize_start_geom = (win_x, win_y, card_w(&prefs), prefs.card_h);
                        set_cursor(&conn, win, &mut active_cursor, cursors.for_resize(rdir));
                        continue;
                    }

                    match hit_test(&renderer, px, py) {
                        Some("pin") => {
                            prefs.always_on_top = !prefs.always_on_top;
                            set_ewmh_state(
                                &conn,
                                root,
                                win,
                                &atoms,
                                atoms.net_wm_state_above,
                                prefs.always_on_top,
                            );
                            prefs.save();
                            dirty = true;
                        }
                        Some("volume") => {
                            show_volume_slider = !show_volume_slider;
                            volume_hide_at = Instant::now() + Duration::from_secs(3);
                            dirty = true;
                        }
                        Some("vol_bar") => {
                            dragging_volume = true;
                            if let Some(r) = renderer.hitboxes.get("vol_bar") {
                                let frac = f64::from(
                                    ((px - (r.x + 10.0)) / (r.w - 20.0).max(1.0)).clamp(0.0, 1.0),
                                );
                                let _ = mpris.cmd_tx.send(MprisCmd::SetVolume(frac));
                            }
                            volume_hide_at = Instant::now() + Duration::from_secs(3);
                            dirty = true;
                        }
                        Some("heart") => {
                            let key = player_state.track.key();
                            if !key.is_empty() {
                                if !favorites.remove(&key) {
                                    favorites.insert(key);
                                }
                                save_favorites(&favorites);
                                dirty = true;
                            }
                        }
                        Some("prev") => {
                            let _ = mpris.cmd_tx.send(MprisCmd::Previous);
                        }
                        Some("next") => {
                            let _ = mpris.cmd_tx.send(MprisCmd::Next);
                        }
                        Some("play") => {
                            let _ = mpris.cmd_tx.send(MprisCmd::PlayPause);
                        }
                        Some("shuffle") => {
                            let _ = mpris.cmd_tx.send(MprisCmd::ToggleShuffle);
                        }
                        Some("repeat") => {
                            let _ = mpris.cmd_tx.send(MprisCmd::CycleLoop);
                        }
                        Some("mic") => {
                            prefs.show_lyrics = !prefs.show_lyrics;
                            apply_resize_window(
                                &conn,
                                win,
                                &prefs,
                                &mut win_w,
                                &mut win_h,
                                win_x,
                                win_y,
                                &mut renderer,
                                true,
                            );
                            prefs.save();
                            dirty = true;
                        }
                        Some("launch_spotify") => {
                            launch_spotify();
                        }
                        Some("progress") => {
                            scrubbing = true;
                            if let Some(r) = renderer.hitboxes.get("progress") {
                                scrub_fraction = f64::from(
                                    ((px - (r.x + 4.0)) / (r.w - 8.0).max(1.0)).clamp(0.0, 1.0),
                                );
                            }
                            dirty = true;
                        }
                        Some("lyrics_area") => {
                            let mut jumped = false;
                            if lyrics.as_ref().is_some_and(|l| l.synced) {
                                for &(y0, y1, ts) in &renderer.lyric_line_rects {
                                    if py >= y0 && py <= y1 {
                                        let dur = player_state.track.duration_sec();
                                        if dur > 0.0 {
                                            let _ =
                                                mpris.cmd_tx.send(MprisCmd::SeekFraction(ts / dur));
                                            lyric_manual_offset = 0.0;
                                            jumped = true;
                                            dirty = true;
                                        }
                                        break;
                                    }
                                }
                            }
                            if !jumped {
                                if let Some((rx, ry)) = query_root_pos(&conn, win, root) {
                                    win_x = rx;
                                    win_y = ry;
                                }
                                dragging_win = true;
                                drag_offset =
                                    (i32::from(e.root_x) - win_x, i32::from(e.root_y) - win_y);
                            }
                        }
                        _ => {
                            if let Some((rx, ry)) = query_root_pos(&conn, win, root) {
                                win_x = rx;
                                win_y = ry;
                            }
                            dragging_win = true;
                            drag_offset =
                                (i32::from(e.root_x) - win_x, i32::from(e.root_y) - win_y);
                        }
                    }
                }
                Event::ButtonRelease(e) if e.detail == 1 => {
                    if resizing_dir.is_some() {
                        resizing_dir = None;
                        let lw = if prefs.show_lyrics {
                            (prefs.card_w_full as f32 * 0.50).ceil() as u32
                        } else {
                            prefs.card_w_compact as u32
                        };
                        renderer.rebuild_cover(lw, prefs.card_h as u32, prefs.show_lyrics, false);
                        prefs.x = Some(win_x);
                        prefs.y = Some(win_y);
                        prefs.save();
                        dirty = true;
                    }
                    if dragging_win {
                        dragging_win = false;
                        prefs.x = Some(win_x);
                        prefs.y = Some(win_y);
                        prefs.save();
                    }
                    if scrubbing {
                        scrubbing = false;
                        let _ = mpris.cmd_tx.send(MprisCmd::SeekFraction(scrub_fraction));
                        dirty = true;
                    }
                    if dragging_volume {
                        dragging_volume = false;
                        volume_hide_at = Instant::now() + Duration::from_secs(2);
                    }
                }
                Event::KeyPress(e) => {
                    // Standard Linux X11 keycodes (evdev): Escape=9, q=24, Space=65, Left=113, Right=114, Up=111, Down=116, n=57, p=33, l=46, -=20, ==21, 0=19
                    match e.detail {
                        9 | 24 => {
                            if menu.open {
                                menu.open = false;
                                dirty = true;
                            } else {
                                should_quit = true;
                            }
                        }
                        65 => {
                            let _ = mpris.cmd_tx.send(MprisCmd::PlayPause);
                        }
                        114 => {
                            let dur = player_state.track.duration_sec();
                            if dur > 0.0 {
                                let _ = mpris.cmd_tx.send(MprisCmd::SeekFraction(
                                    (player_state.current_position_sec() + 5.0) / dur,
                                ));
                            }
                        }
                        113 => {
                            let dur = player_state.track.duration_sec();
                            if dur > 0.0 {
                                let _ = mpris.cmd_tx.send(MprisCmd::SeekFraction(
                                    (player_state.current_position_sec() - 5.0) / dur,
                                ));
                            }
                        }
                        57 => {
                            let _ = mpris.cmd_tx.send(MprisCmd::Next);
                        }
                        33 => {
                            let _ = mpris.cmd_tx.send(MprisCmd::Previous);
                        }
                        111 => {
                            let _ = mpris.cmd_tx.send(MprisCmd::AdjustVolume(0.05));
                            show_volume_slider = true;
                            volume_hide_at = Instant::now() + Duration::from_secs(2);
                            dirty = true;
                        }
                        116 => {
                            let _ = mpris.cmd_tx.send(MprisCmd::AdjustVolume(-0.05));
                            show_volume_slider = true;
                            volume_hide_at = Instant::now() + Duration::from_secs(2);
                            dirty = true;
                        }
                        46 => {
                            prefs.show_lyrics = !prefs.show_lyrics;
                            apply_resize_window(
                                &conn,
                                win,
                                &prefs,
                                &mut win_w,
                                &mut win_h,
                                win_x,
                                win_y,
                                &mut renderer,
                                true,
                            );
                            prefs.save();
                            dirty = true;
                        }
                        21 => {
                            if prefs.show_lyrics {
                                prefs.card_w_full =
                                    (prefs.card_w_full as f32 * 1.08).round() as i32;
                            } else {
                                prefs.card_w_compact =
                                    (prefs.card_w_compact as f32 * 1.08).round() as i32;
                            }
                            prefs.card_h = (prefs.card_h as f32 * 1.08).round() as i32;
                            prefs.clamp();
                            apply_resize_window(
                                &conn,
                                win,
                                &prefs,
                                &mut win_w,
                                &mut win_h,
                                win_x,
                                win_y,
                                &mut renderer,
                                true,
                            );
                            prefs.save();
                            dirty = true;
                        }
                        20 => {
                            if prefs.show_lyrics {
                                prefs.card_w_full =
                                    (prefs.card_w_full as f32 / 1.08).round() as i32;
                            } else {
                                prefs.card_w_compact =
                                    (prefs.card_w_compact as f32 / 1.08).round() as i32;
                            }
                            prefs.card_h = (prefs.card_h as f32 / 1.08).round() as i32;
                            prefs.clamp();
                            apply_resize_window(
                                &conn,
                                win,
                                &prefs,
                                &mut win_w,
                                &mut win_h,
                                win_x,
                                win_y,
                                &mut renderer,
                                true,
                            );
                            prefs.save();
                            dirty = true;
                        }
                        19 => {
                            prefs.card_w_full = DEFAULT_CARD_W_FULL;
                            prefs.card_w_compact = DEFAULT_CARD_W_COMPACT;
                            prefs.card_h = DEFAULT_CARD_H;
                            apply_resize_window(
                                &conn,
                                win,
                                &prefs,
                                &mut win_w,
                                &mut win_h,
                                win_x,
                                win_y,
                                &mut renderer,
                                true,
                            );
                            prefs.save();
                            dirty = true;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if should_quit {
            prefs.x = Some(win_x);
            prefs.y = Some(win_y);
            prefs.save();
            back_buf.free(&conn);
            break;
        }

        // 4. Advance animations
        let now = Instant::now();
        let dt = now
            .duration_since(last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        last_frame = now;

        if palette.max_diff(target_palette) > 0.002 {
            palette = palette.lerp(target_palette, 1.0 - (-7.5 * dt).exp());
            dirty = true;
        } else if palette.max_diff(target_palette) > 0.0 {
            palette = target_palette;
            dirty = true;
        }

        if show_volume_slider
            && !dragging_volume
            && hover_id != Some("volume")
            && hover_id != Some("vol_bar")
            && now >= volume_hide_at
        {
            show_volume_slider = false;
            dirty = true;
        }

        if lyric_manual_offset != 0.0 && now >= lyric_manual_until {
            lyric_manual_offset *= (-8.0 * dt).exp();
            if lyric_manual_offset.abs() < 0.5 {
                lyric_manual_offset = 0.0;
            }
            dirty = true;
        }

        if (lyric_target_scroll_y - lyric_scroll_y).abs() > 0.5 {
            dirty = true;
        }

        // 5. Render & present if dirty
        if dirty {
            let mut ui = UiInput {
                state: &player_state,
                prefs: &prefs,
                favorites: &favorites,
                palette,
                lyrics: lyrics.as_ref(),
                lyrics_ver,
                lyrics_loading,
                hover_id,
                resizing: resizing_dir.is_some(),
                hover_resize: hover_resize.is_some(),
                scrubbing,
                scrub_fraction,
                show_volume_slider,
                lyric_scroll_y: &mut lyric_scroll_y,
                lyric_target_scroll_y: &mut lyric_target_scroll_y,
                lyric_manual_offset,
                menu: &menu,
            };
            if let Some(pm) = renderer.render(&mut ui) {
                rgba_to_bgra(pm.data(), &mut bgra_buf);
                back_buf.present(&conn, pm.width() as u16, pm.height() as u16, &bgra_buf);
            }
            dirty = false;
        }

        // Adaptive poll timeout (-1 = asleep at 0% CPU when paused/idle)
        let timeout_ms: i32 = if palette.max_diff(target_palette) > 0.002
            || (lyric_target_scroll_y - lyric_scroll_y).abs() > 0.5
            || (lyric_manual_offset != 0.0 && now >= lyric_manual_until)
        {
            33
        } else if (show_volume_slider && !dragging_volume) || lyric_manual_offset != 0.0 {
            250
        } else if player_state.is_playing() {
            if prefs.show_lyrics && lyrics.as_ref().is_some_and(|l| l.synced) {
                160
            } else {
                450
            }
        } else {
            -1 // Completely asleep until X11 event or D-Bus signal!
        };

        let mut fds = [
            PollFd {
                fd: x11_fd,
                events: POLLIN,
                revents: 0,
            },
            PollFd {
                fd: wake_fd,
                events: POLLIN,
                revents: 0,
            },
        ];
        let ready = unsafe { poll(fds.as_mut_ptr(), fds.len(), timeout_ms) };
        if ready == 0 && player_state.is_playing() {
            dirty = true;
        }
        if fds[1].revents & POLLIN != 0 {
            let mut drain = [0u8; 64];
            while wake_rx.read(&mut drain).unwrap_or(0) > 0 {}
        }
    }

    Ok(())
}

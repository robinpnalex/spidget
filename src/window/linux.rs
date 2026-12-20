use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Context, Result};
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

use crate::app::{App, AppAction, AppKey, CursorKind, ResizeDir};
use crate::render::rgba_to_bgra;
use crate::state::{
    MAX_CARD_H, MAX_CARD_W_COMPACT, MAX_CARD_W_FULL, MIN_CARD_H, MIN_CARD_W_COMPACT,
    MIN_CARD_W_FULL,
};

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

    fn get(&self, kind: CursorKind) -> u32 {
        match kind {
            CursorKind::Default => self.default,
            CursorKind::Pointer => self.pointer,
            CursorKind::ResizeEw => self.ew,
            CursorKind::ResizeNs => self.ns,
            CursorKind::ResizeNwse => self.nwse,
            CursorKind::ResizeNesw => self.nesw,
        }
    }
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
    let action = u32::from(enable);
    let ev = ClientMessageEvent::new(32, win, atoms.net_wm_state, [action, state_atom, 0, 1, 0]);
    let _ = conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ev,
    );
}

fn query_root_pos(conn: &RustConnection, win: u32, root: u32) -> Option<(i32, i32)> {
    let reply = conn
        .translate_coordinates(win, root, 0, 0)
        .ok()?
        .reply()
        .ok()?;
    Some((i32::from(reply.dst_x), i32::from(reply.dst_y)))
}

fn map_x11_keycode(code: u8) -> Option<AppKey> {
    match code {
        9 => Some(AppKey::Escape),
        24 => Some(AppKey::Quit),
        65 => Some(AppKey::Space),
        113 => Some(AppKey::Left),
        114 => Some(AppKey::Right),
        111 => Some(AppKey::Up),
        116 => Some(AppKey::Down),
        57 => Some(AppKey::Next),
        33 => Some(AppKey::Prev),
        46 => Some(AppKey::ToggleLyrics),
        21 => Some(AppKey::ScaleUp),
        20 => Some(AppKey::ScaleDown),
        19 => Some(AppKey::ScaleReset),
        _ => None,
    }
}

pub fn run() -> Result<()> {
    let (conn, screen_num) = RustConnection::connect(None).context("connect to X11 display")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let (depth, visual_id) = find_argb_visual(screen).ok_or_else(|| {
        anyhow!("No 32-bit ARGB TrueColor visual available (compositor required)")
    })?;

    let atoms = Atoms::intern(&conn)?;
    let cursors = Cursors::load(&conn, screen_num);

    let (mut wake_rx, wake_tx) = UnixStream::pair()?;
    wake_rx.set_nonblocking(true)?;
    wake_tx.set_nonblocking(true)?;
    let wake_tx = Arc::new(Mutex::new(wake_tx));
    let waker: Arc<dyn Fn() + Send + Sync> = {
        let tx = Arc::clone(&wake_tx);
        Arc::new(move || {
            if let Ok(mut s) = tx.lock() {
                let _ = s.write(&[1u8]);
            }
        })
    };

    let mut app = App::new(waker)?;
    let (win_w, win_h) = app.win_size();
    let mut win_x = app
        .prefs
        .x
        .unwrap_or_else(|| (screen.width_in_pixels as i32) - (win_w as i32) - 28);
    let mut win_y = app.prefs.y.unwrap_or(52);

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
    conn.change_property32(
        PropMode::REPLACE,
        win,
        atoms.wm_protocols,
        AtomEnum::ATOM,
        &[atoms.wm_delete_window],
    )?;

    let mut init_states = vec![
        atoms.net_wm_state_skip_taskbar,
        atoms.net_wm_state_skip_pager,
    ];
    if app.prefs.always_on_top {
        init_states.push(atoms.net_wm_state_above);
    }
    if app.prefs.sticky {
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

    let mut bgra_buf = Vec::new();
    let mut back_buf = BackBuffer::new(win, gc, depth);
    let mut active_cursor = cursors.default;

    let mut dragging_win = false;
    let mut drag_offset = (0i32, 0i32);
    let mut resizing_dir: Option<ResizeDir> = None;
    let mut resize_start_ptr = (0i32, 0i32);
    let mut resize_start_geom = (0i32, 0i32, 0i32, 0i32);

    let x11_fd = conn.stream().as_raw_fd();
    let wake_fd = wake_rx.as_raw_fd();

    let set_cursor = |conn: &RustConnection, cur: &mut u32, next: u32| {
        if *cur != next && next != 0 {
            *cur = next;
            let _ =
                conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().cursor(next));
            let _ = conn.flush();
        }
    };

    loop {
        app.drain_async();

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
            let mut actions = Vec::new();
            let mut last_root = (0i32, 0i32);

            match ev {
                Event::Expose(_) | Event::ConfigureNotify(_) => app.dirty = true,
                Event::ClientMessage(e) => {
                    if e.type_ == atoms.wm_protocols
                        && e.data.as_data32()[0] == atoms.wm_delete_window
                    {
                        should_quit = true;
                    }
                }
                Event::LeaveNotify(_) => actions = app.on_pointer_leave(),
                Event::MotionNotify(e) => {
                    if let Some(rdir) = resizing_dir {
                        let dx = i32::from(e.root_x) - resize_start_ptr.0;
                        let dy = i32::from(e.root_y) - resize_start_ptr.1;
                        let (sx, sy, sw, sh) = resize_start_geom;
                        let (min_w, max_w) = if app.prefs.show_lyrics {
                            (MIN_CARD_W_FULL, MAX_CARD_W_FULL)
                        } else {
                            (MIN_CARD_W_COMPACT, MAX_CARD_W_COMPACT)
                        };
                        let (mut nx, mut ny, mut nw, mut nh) = (sx, sy, sw, sh);
                        if matches!(rdir, ResizeDir::E | ResizeDir::Ne | ResizeDir::Se) {
                            nw = (sw + dx).clamp(min_w, max_w);
                        }
                        if matches!(rdir, ResizeDir::S | ResizeDir::Sw | ResizeDir::Se) {
                            nh = (sh + dy).clamp(MIN_CARD_H, MAX_CARD_H);
                        }
                        if matches!(rdir, ResizeDir::W | ResizeDir::Nw | ResizeDir::Sw) {
                            let clamped = (sw - dx).clamp(min_w, max_w);
                            nx = sx + (sw - clamped);
                            nw = clamped;
                        }
                        if matches!(rdir, ResizeDir::N | ResizeDir::Nw | ResizeDir::Ne) {
                            let clamped = (sh - dy).clamp(MIN_CARD_H, MAX_CARD_H);
                            ny = sy + (sh - clamped);
                            nh = clamped;
                        }
                        if app.prefs.show_lyrics {
                            app.prefs.card_w_full = nw;
                        } else {
                            app.prefs.card_w_compact = nw;
                        }
                        app.prefs.card_h = nh;
                        win_x = nx;
                        win_y = ny;
                        let (ww, wh) = app.win_size();
                        let _ = conn.configure_window(
                            win,
                            &ConfigureWindowAux::new()
                                .x(win_x)
                                .y(win_y)
                                .width(u32::from(ww))
                                .height(u32::from(wh)),
                        );
                        let _ = conn.flush();
                        app.dirty = true;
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
                    actions = app.on_pointer_move(f32::from(e.event_x), f32::from(e.event_y));
                }
                Event::ButtonPress(e) => {
                    let px = f32::from(e.event_x);
                    let py = f32::from(e.event_y);
                    last_root = (i32::from(e.root_x), i32::from(e.root_y));
                    if e.detail == 4 || e.detail == 5 {
                        app.on_scroll(px, py, if e.detail == 4 { 1.0 } else { -1.0 });
                    } else if e.detail == 1 || e.detail == 3 {
                        actions = app.on_pointer_down(px, py, e.detail == 3);
                    }
                }
                Event::ButtonRelease(e) if e.detail == 1 => {
                    if resizing_dir.is_some() {
                        resizing_dir = None;
                        app.resizing = false;
                        app.rebuild_cover(false);
                        app.save_position(win_x, win_y);
                        app.dirty = true;
                    }
                    if dragging_win {
                        dragging_win = false;
                        app.save_position(win_x, win_y);
                    }
                    app.on_pointer_up();
                }
                Event::KeyPress(e) => {
                    if let Some(k) = map_x11_keycode(e.detail) {
                        actions = app.on_key(k);
                    }
                }
                _ => {}
            }

            for act in actions {
                match act {
                    AppAction::SetCursor(kind) => {
                        set_cursor(&conn, &mut active_cursor, cursors.get(kind))
                    }
                    AppAction::StartDragWindow => {
                        if let Some((rx, ry)) = query_root_pos(&conn, win, root) {
                            win_x = rx;
                            win_y = ry;
                        }
                        dragging_win = true;
                        drag_offset = (last_root.0 - win_x, last_root.1 - win_y);
                    }
                    AppAction::StartResizeWindow(dir) => {
                        if let Some((rx, ry)) = query_root_pos(&conn, win, root) {
                            win_x = rx;
                            win_y = ry;
                        }
                        resizing_dir = Some(dir);
                        app.resizing = true;
                        resize_start_ptr = last_root;
                        resize_start_geom = (win_x, win_y, app.card_w(), app.prefs.card_h);
                    }
                    AppAction::ResizeWindow { w, h } => {
                        let _ = conn.configure_window(
                            win,
                            &ConfigureWindowAux::new()
                                .width(u32::from(w))
                                .height(u32::from(h)),
                        );
                        let _ = conn.flush();
                    }
                    AppAction::SetAlwaysOnTop(on) => {
                        set_ewmh_state(&conn, root, win, &atoms, atoms.net_wm_state_above, on);
                        let _ = conn.flush();
                    }
                    AppAction::SetSticky(on) => {
                        set_ewmh_state(&conn, root, win, &atoms, atoms.net_wm_state_sticky, on);
                        let _ = conn.flush();
                    }
                    AppAction::Quit => should_quit = true,
                }
            }
        }

        if should_quit {
            app.save_position(win_x, win_y);
            back_buf.free(&conn);
            break;
        }

        app.advance_animations();
        if let Some(pm) = app.render_if_dirty() {
            rgba_to_bgra(pm.data(), &mut bgra_buf);
            back_buf.present(&conn, pm.width() as u16, pm.height() as u16, &bgra_buf);
        }

        let timeout_ms = app.next_timeout_ms().map(|ms| ms as i32).unwrap_or(-1);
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
        if ready == 0 && app.player_state.is_playing() {
            app.dirty = true;
        }
        if fds[1].revents & POLLIN != 0 {
            let mut drain = [0u8; 64];
            while wake_rx.read(&mut drain).unwrap_or(0) > 0 {}
        }
    }

    Ok(())
}

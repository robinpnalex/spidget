use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use winit::application::ApplicationHandler;
#[cfg(target_os = "macos")]
use winit::dpi::{LogicalPosition, LogicalSize};
#[cfg(target_os = "windows")]
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{CursorIcon, ResizeDirection, Window, WindowAttributes, WindowId, WindowLevel};

use crate::app::{App, AppAction, AppKey, CursorKind, ResizeDir};
use crate::state::{MAX_CARD_H, MAX_CARD_W_FULL, MIN_CARD_H, MIN_CARD_W_COMPACT, SHADOW_PAD};

#[derive(Debug)]
struct WakeEvent;

fn map_cursor(kind: CursorKind) -> CursorIcon {
    match kind {
        CursorKind::Default => CursorIcon::Default,
        CursorKind::Pointer => CursorIcon::Pointer,
        CursorKind::ResizeEw => CursorIcon::EwResize,
        CursorKind::ResizeNs => CursorIcon::NsResize,
        CursorKind::ResizeNwse => CursorIcon::NwseResize,
        CursorKind::ResizeNesw => CursorIcon::NeswResize,
    }
}

fn map_resize(dir: ResizeDir) -> ResizeDirection {
    match dir {
        ResizeDir::N => ResizeDirection::North,
        ResizeDir::S => ResizeDirection::South,
        ResizeDir::E => ResizeDirection::East,
        ResizeDir::W => ResizeDirection::West,
        ResizeDir::Nw => ResizeDirection::NorthWest,
        ResizeDir::Ne => ResizeDirection::NorthEast,
        ResizeDir::Sw => ResizeDirection::SouthWest,
        ResizeDir::Se => ResizeDirection::SouthEast,
    }
}

fn map_key(key: &Key) -> Option<AppKey> {
    match key {
        Key::Named(NamedKey::Escape) => Some(AppKey::Escape),
        Key::Named(NamedKey::Space) => Some(AppKey::Space),
        Key::Named(NamedKey::ArrowLeft) => Some(AppKey::Left),
        Key::Named(NamedKey::ArrowRight) => Some(AppKey::Right),
        Key::Named(NamedKey::ArrowUp) => Some(AppKey::Up),
        Key::Named(NamedKey::ArrowDown) => Some(AppKey::Down),
        Key::Character(s) => match s.as_str() {
            "q" | "Q" => Some(AppKey::Quit),
            "n" | "N" => Some(AppKey::Next),
            "p" | "P" | "b" | "B" => Some(AppKey::Prev),
            "l" | "L" => Some(AppKey::ToggleLyrics),
            "+" | "=" => Some(AppKey::ScaleUp),
            "-" | "_" => Some(AppKey::ScaleDown),
            "0" => Some(AppKey::ScaleReset),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(target_os = "macos")]
mod native_present {
    use std::ffi::{c_char, c_void, CString};
    use std::ptr;

    use tiny_skia::Pixmap;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    #[link(name = "objc")]
    extern "C" {
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_msgSend();
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize)
            -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> *const c_void;
        fn CGColorSpaceRelease(cs: *const c_void);
        fn CGDataProviderCreateWithCFData(data: *const c_void) -> *const c_void;
        fn CGDataProviderRelease(provider: *const c_void);
        fn CGImageCreate(
            width: usize,
            height: usize,
            bits_per_component: usize,
            bits_per_pixel: usize,
            bytes_per_row: usize,
            space: *const c_void,
            bitmap_info: u32,
            provider: *const c_void,
            decode: *const f64,
            should_interpolate: bool,
            intent: i32,
        ) -> *const c_void;
        fn CGImageRelease(image: *const c_void);
    }

    // kCGBitmapByteOrder32Big (4 << 12) | kCGImageAlphaPremultipliedLast (1)
    const BITMAP_INFO_RGBA_PREMUL: u32 = (4 << 12) | 1;

    pub fn setup(_window: &Window) {}

    pub fn present(window: &Window, pm: &Pixmap) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return;
        };
        let ns_view = appkit.ns_view.as_ptr();

        unsafe {
            let sel_wants = CString::new("setWantsLayer:").unwrap();
            let sel_layer = CString::new("layer").unwrap();
            let sel_contents = CString::new("setContents:").unwrap();

            let msg_set_bool = std::mem::transmute::<
                *const (),
                unsafe extern "C" fn(*mut c_void, *const c_void, bool),
            >(objc_msgSend as *const ());
            let msg_get_ptr = std::mem::transmute::<
                *const (),
                unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void,
            >(objc_msgSend as *const ());
            let msg_set_ptr = std::mem::transmute::<
                *const (),
                unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void),
            >(objc_msgSend as *const ());

            msg_set_bool(ns_view, sel_registerName(sel_wants.as_ptr()), true);
            let layer = msg_get_ptr(ns_view, sel_registerName(sel_layer.as_ptr()));
            if layer.is_null() {
                return;
            }

            let w = pm.width() as usize;
            let h = pm.height() as usize;
            let data = pm.data();
            let cf_data = CFDataCreate(ptr::null(), data.as_ptr(), data.len() as isize);
            if cf_data.is_null() {
                return;
            }
            let provider = CGDataProviderCreateWithCFData(cf_data);
            let cs = CGColorSpaceCreateDeviceRGB();
            let cg_img = CGImageCreate(
                w,
                h,
                8,
                32,
                w * 4,
                cs,
                BITMAP_INFO_RGBA_PREMUL,
                provider,
                ptr::null(),
                true,
                0,
            );
            if !cg_img.is_null() {
                msg_set_ptr(layer, sel_registerName(sel_contents.as_ptr()), cg_img);
                CGImageRelease(cg_img);
            }
            CGColorSpaceRelease(cs);
            CGDataProviderRelease(provider);
            CFRelease(cf_data);
        }
    }
}

#[cfg(target_os = "windows")]
mod native_present {
    use std::ffi::c_void;
    use std::ptr;

    use tiny_skia::Pixmap;
    use windows::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
        AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, UpdateLayeredWindow, GWL_EXSTYLE, ULW_ALPHA,
        WS_EX_LAYERED,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    use crate::render::rgba_to_bgra;

    fn hwnd_of(window: &Window) -> Option<HWND> {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return None;
        };
        Some(HWND(win32.hwnd.get() as *mut c_void))
    }

    pub fn setup(window: &Window) {
        if let Some(hwnd) = hwnd_of(window) {
            unsafe {
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | (WS_EX_LAYERED.0 as isize));
            }
        }
    }

    pub fn present(window: &Window, pm: &Pixmap) {
        let Some(hwnd) = hwnd_of(window) else {
            return;
        };
        let w = pm.width() as i32;
        let h = pm.height() as i32;
        if w <= 0 || h <= 0 {
            return;
        }
        let mut bgra = Vec::new();
        rgba_to_bgra(pm.data(), &mut bgra);

        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.is_invalid() {
                return;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                return;
            };
            if !bits.is_null() {
                ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
            }
            let old = SelectObject(mem_dc, hbmp);
            let size = SIZE { cx: w, cy: h };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                None,
                Some(&size),
                Some(mem_dc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem_dc, old);
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
        }
    }
}

struct Host {
    app: App,
    window: Option<Window>,
    cursor_pos: (f32, f32),
}

impl Host {
    fn handle_actions(&mut self, actions: Vec<AppAction>, event_loop: &ActiveEventLoop) {
        let Some(ref win) = self.window else {
            return;
        };
        for act in actions {
            match act {
                AppAction::SetCursor(k) => win.set_cursor(map_cursor(k)),
                AppAction::StartDragWindow => {
                    let _ = win.drag_window();
                }
                AppAction::StartResizeWindow(dir) => {
                    let _ = win.drag_resize_window(map_resize(dir));
                }
                AppAction::ResizeWindow { w, h } => {
                    #[cfg(target_os = "macos")]
                    let _ = win.request_inner_size(LogicalSize::new(f64::from(w), f64::from(h)));
                    #[cfg(target_os = "windows")]
                    let _ = win.request_inner_size(PhysicalSize::new(w as u32, h as u32));
                }
                AppAction::SetAlwaysOnTop(on) => {
                    win.set_window_level(if on {
                        WindowLevel::AlwaysOnTop
                    } else {
                        WindowLevel::Normal
                    });
                }
                AppAction::SetSticky(_) => {}
                AppAction::Quit => {
                    if let Ok(pos) = win.outer_position() {
                        self.app.save_position(pos.x, pos.y);
                    }
                    event_loop.exit();
                }
            }
        }
    }

    fn redraw(&mut self) {
        if let (Some(ref win), Some(pm)) = (&self.window, self.app.render_if_dirty()) {
            native_present::present(win, &pm);
        }
    }

    fn update_control_flow(&self, event_loop: &ActiveEventLoop) {
        match self.app.next_timeout_ms() {
            Some(ms) => {
                event_loop.set_control_flow(ControlFlow::WaitUntil(
                    Instant::now() + Duration::from_millis(ms),
                ));
            }
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}

impl ApplicationHandler<WakeEvent> for Host {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let (w, h) = self.app.win_size();
        let mut attrs = WindowAttributes::default()
            .with_title("Spidget")
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(true)
            .with_window_level(if self.app.prefs.always_on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });

        #[cfg(target_os = "macos")]
        {
            attrs = attrs
                .with_inner_size(LogicalSize::new(f64::from(w), f64::from(h)))
                .with_min_inner_size(LogicalSize::new(
                    f64::from(MIN_CARD_W_COMPACT + SHADOW_PAD * 2),
                    f64::from(MIN_CARD_H + SHADOW_PAD * 2),
                ))
                .with_max_inner_size(LogicalSize::new(
                    f64::from(MAX_CARD_W_FULL + SHADOW_PAD * 2),
                    f64::from(MAX_CARD_H + SHADOW_PAD * 2),
                ));
            if let (Some(x), Some(y)) = (self.app.prefs.x, self.app.prefs.y) {
                attrs = attrs.with_position(LogicalPosition::new(f64::from(x), f64::from(y)));
            }
        }

        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs
                .with_inner_size(PhysicalSize::new(w as u32, h as u32))
                .with_min_inner_size(PhysicalSize::new(
                    (MIN_CARD_W_COMPACT + SHADOW_PAD * 2) as u32,
                    (MIN_CARD_H + SHADOW_PAD * 2) as u32,
                ))
                .with_max_inner_size(PhysicalSize::new(
                    (MAX_CARD_W_FULL + SHADOW_PAD * 2) as u32,
                    (MAX_CARD_H + SHADOW_PAD * 2) as u32,
                ))
                .with_skip_taskbar(true);
            if let (Some(x), Some(y)) = (self.app.prefs.x, self.app.prefs.y) {
                attrs = attrs.with_position(PhysicalPosition::new(x, y));
            }
        }

        if let Ok(win) = event_loop.create_window(attrs) {
            native_present::setup(&win);
            self.window = Some(win);
            self.app.dirty = true;
            self.redraw();
            self.update_control_flow(event_loop);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _event: WakeEvent) {
        self.app.drain_async();
        self.app.advance_animations();
        self.redraw();
        self.update_control_flow(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.app.drain_async();
        self.app.advance_animations();
        if self.app.player_state.is_playing() {
            self.app.dirty = true;
        }
        self.redraw();
        self.update_control_flow(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        #[cfg(target_os = "macos")]
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor())
            .unwrap_or(1.0);
        #[cfg(target_os = "windows")]
        let scale = 1.0;

        match event {
            WindowEvent::CloseRequested => {
                if let Some(ref win) = self.window {
                    if let Ok(pos) = win.outer_position() {
                        self.app.save_position(pos.x, pos.y);
                    }
                }
                event_loop.exit();
            }
            WindowEvent::RedrawRequested => {
                self.app.dirty = true;
                self.redraw();
            }
            WindowEvent::Resized(size) => {
                let logical = size.to_logical::<f64>(scale);
                self.app.set_window_size_from_os(
                    logical.width.round() as i32,
                    logical.height.round() as i32,
                    false,
                );
                self.app.prefs.save();
                self.redraw();
            }
            WindowEvent::Moved(pos) => {
                self.app.save_position(pos.x, pos.y);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let logical = position.to_logical::<f64>(scale);
                self.cursor_pos = (logical.x as f32, logical.y as f32);
                let actions = self
                    .app
                    .on_pointer_move(self.cursor_pos.0, self.cursor_pos.1);
                self.handle_actions(actions, event_loop);
                self.redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                let actions = self.app.on_pointer_leave();
                self.handle_actions(actions, event_loop);
                self.redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => match (state, button) {
                (ElementState::Pressed, MouseButton::Left) => {
                    let actions =
                        self.app
                            .on_pointer_down(self.cursor_pos.0, self.cursor_pos.1, false);
                    self.handle_actions(actions, event_loop);
                    self.redraw();
                }
                (ElementState::Pressed, MouseButton::Right) => {
                    let actions =
                        self.app
                            .on_pointer_down(self.cursor_pos.0, self.cursor_pos.1, true);
                    self.handle_actions(actions, event_loop);
                    self.redraw();
                }
                (ElementState::Released, MouseButton::Left) => {
                    self.app.on_pointer_up();
                    self.redraw();
                }
                _ => {}
            },
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 20.0) as f32,
                };
                if dy.abs() > 0.01 {
                    self.app.on_scroll(self.cursor_pos.0, self.cursor_pos.1, dy);
                    self.redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if let Some(k) = map_key(&event.logical_key) {
                    let actions = self.app.on_key(k);
                    self.handle_actions(actions, event_loop);
                    self.redraw();
                }
            }
            _ => {}
        }
        self.update_control_flow(event_loop);
    }
}

pub fn run() -> Result<()> {
    let event_loop = EventLoop::<WakeEvent>::with_user_event().build()?;
    let proxy: EventLoopProxy<WakeEvent> = event_loop.create_proxy();
    let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = proxy.send_event(WakeEvent);
    });
    let app = App::new(waker)?;
    let mut host = Host {
        app,
        window: None,
        cursor_pos: (0.0, 0.0),
    };
    event_loop.run_app(&mut host)?;
    Ok(())
}

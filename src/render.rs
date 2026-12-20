use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;

use image::{imageops::FilterType, DynamicImage};
use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint,
    Path, PathBuilder, Pixmap, PixmapPaint, Point, Rect, SpreadMode, Stroke, Transform,
};

use crate::colors::{Palette, Rgb};
use crate::lyrics::LyricsResult;
use crate::state::{format_mmss, PlayerState, Prefs, CORNER_R, DEFAULT_CARD_H, SHADOW_PAD};
use crate::text::{Fonts, TextStyle};

#[derive(Clone, Copy, Debug)]
pub struct HitRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl HitRect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

#[derive(Clone, Debug)]
pub struct WrappedLyric {
    pub idx: usize,
    pub lines: Vec<String>,
    pub y: f32,
    pub h: f32,
    pub time_sec: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    ToggleTop,
    ToggleSticky,
    ToggleLyrics,
    SizeSmall,
    SizeDefault,
    SizeLarge,
    SizeXL,
    OpenSpotify,
    Quit,
}

pub struct MenuState {
    pub open: bool,
    pub x: f32,
    pub y: f32,
    pub hovered: Option<usize>,
    pub items: Vec<(String, Option<bool>, MenuAction)>,
}

impl Default for MenuState {
    fn default() -> Self {
        Self {
            open: false,
            x: 0.0,
            y: 0.0,
            hovered: None,
            items: Vec::new(),
        }
    }
}

pub struct UiInput<'a> {
    pub state: &'a PlayerState,
    pub prefs: &'a Prefs,
    pub favorites: &'a HashSet<String>,
    pub palette: Palette,
    pub lyrics: Option<&'a LyricsResult>,
    pub lyrics_ver: u64,
    pub lyrics_loading: bool,
    pub hover_id: Option<&'a str>,
    pub resizing: bool,
    pub hover_resize: bool,
    pub scrubbing: bool,
    pub scrub_fraction: f64,
    pub show_volume_slider: bool,
    pub lyric_scroll_y: &'a mut f32,
    pub lyric_target_scroll_y: &'a mut f32,
    pub lyric_manual_offset: f32,
    pub menu: &'a MenuState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BgCacheKey {
    cw: i32,
    ch: i32,
    show_lyrics: bool,
    idle: bool,
    cover_ver: u64,
    bg_u8: (u8, u8, u8),
}

pub struct Renderer {
    fonts: Fonts,
    cover_img: Option<DynamicImage>,
    cover_pixmap: Option<Pixmap>,
    cover_size: (u32, u32),
    cover_ver: u64,

    bg_cache: Option<Pixmap>,
    bg_cache_key: Option<BgCacheKey>,

    lyric_cache_key: Option<(u64, i32, i32)>,
    lyric_wrapped: Vec<WrappedLyric>,
    lyric_total_y: f32,

    pub hitboxes: HashMap<&'static str, HitRect>,
    pub lyric_line_rects: Vec<(f32, f32, f64)>,
    pub menu_item_rects: Vec<(HitRect, MenuAction)>,
}

impl Renderer {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            fonts: Fonts::load()?,
            cover_img: None,
            cover_pixmap: None,
            cover_size: (0, 0),
            cover_ver: 0,
            bg_cache: None,
            bg_cache_key: None,
            lyric_cache_key: None,
            lyric_wrapped: Vec::new(),
            lyric_total_y: 0.0,
            hitboxes: HashMap::new(),
            lyric_line_rects: Vec::new(),
            menu_item_rects: Vec::new(),
        })
    }

    pub fn set_cover(
        &mut self,
        img: Option<DynamicImage>,
        left_w: u32,
        card_h: u32,
        show_lyrics: bool,
    ) {
        self.cover_img = img;
        self.cover_pixmap = None;
        self.cover_size = (0, 0);
        self.cover_ver = self.cover_ver.wrapping_add(1);
        self.bg_cache = None;
        self.bg_cache_key = None;
        self.rebuild_cover(left_w, card_h, show_lyrics, false);
    }

    pub fn rebuild_cover(&mut self, left_w: u32, card_h: u32, show_lyrics: bool, fast: bool) {
        let Some(ref img) = self.cover_img else {
            return;
        };
        let tw = left_w + if show_lyrics { 34 } else { 4 };
        let th = card_h.max(1);
        if self.cover_size == (tw, th) && !fast && self.cover_pixmap.is_some() {
            return;
        }
        let filter = if fast {
            FilterType::Triangle
        } else {
            FilterType::Lanczos3
        };
        let fitted = img.resize_to_fill(tw.max(1), th, filter).to_rgba8();
        if let Some(mut pm) = Pixmap::new(fitted.width(), fitted.height()) {
            let src = fitted.as_raw();
            let dst = pm.data_mut();
            // Cover art is opaque (alpha=255), so RGBA == premultiplied RGBA
            dst.copy_from_slice(src);
            self.cover_pixmap = Some(pm);
            self.cover_size = (tw, th);
            self.cover_ver = self.cover_ver.wrapping_add(1);
            self.bg_cache = None;
            self.bg_cache_key = None;
        }
    }

    pub fn invalidate_lyrics(&mut self) {
        self.lyric_cache_key = None;
        self.lyric_wrapped.clear();
        self.lyric_total_y = 0.0;
    }

    fn card_w(prefs: &Prefs) -> f32 {
        (if prefs.show_lyrics {
            prefs.card_w_full
        } else {
            prefs.card_w_compact
        }) as f32
    }

    fn left_w(prefs: &Prefs) -> f32 {
        let cw = Self::card_w(prefs);
        if prefs.show_lyrics {
            cw * 0.50
        } else {
            cw
        }
    }

    fn scale(prefs: &Prefs) -> f32 {
        (prefs.card_h as f32 / DEFAULT_CARD_H as f32).clamp(0.78, 1.65)
    }

    fn ensure_bg_cache(&mut self, prefs: &Prefs, palette: Palette, idle: bool) {
        let cw = Self::card_w(prefs) as i32;
        let ch = prefs.card_h;
        let key = BgCacheKey {
            cw,
            ch,
            show_lyrics: prefs.show_lyrics,
            idle,
            cover_ver: self.cover_ver,
            bg_u8: palette.bg_dark.to_u8(),
        };
        if self.bg_cache.is_some() && self.bg_cache_key == Some(key) {
            return;
        }

        let win_w = (cw + SHADOW_PAD * 2) as u32;
        let win_h = (ch + SHADOW_PAD * 2) as u32;
        let Some(mut pm) = Pixmap::new(win_w, win_h) else {
            return;
        };

        let ox = SHADOW_PAD as f32;
        let oy = SHADOW_PAD as f32;
        let cwf = cw as f32;
        let chf = ch as f32;

        for (i, alpha) in [(8.0f32, 0.04f32), (5.0, 0.07), (2.0, 0.12)] {
            if let Some(p) = rounded_rect_path(
                ox - i * 0.4,
                oy + i * 0.55,
                cwf + i * 0.8,
                chf + i * 0.6,
                CORNER_R + i * 0.4,
            ) {
                let mut paint = Paint::default();
                paint.set_color(Color::from_rgba(0.0, 0.0, 0.0, alpha).unwrap());
                paint.anti_alias = true;
                pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }

        let mut mask = Mask::new(win_w, win_h).unwrap();
        if let Some(p) = rounded_rect_path(ox, oy, cwf, chf, CORNER_R) {
            mask.fill_path(&p, FillRule::Winding, true, Transform::identity());
        }

        let bg = palette.bg_dark;
        let mut bg_paint = Paint::default();
        bg_paint.set_color(bg.to_color(1.0));
        if let Some(r) = Rect::from_xywh(ox, oy, cwf, chf) {
            pm.fill_rect(r, &bg_paint, Transform::identity(), Some(&mask));
        }

        if !idle {
            let lw = Self::left_w(prefs);
            if let Some(ref cov) = self.cover_pixmap {
                let target_w = lw + if prefs.show_lyrics { 34.0 } else { 4.0 };
                let target_h = chf;
                let cw_src = cov.width().max(1) as f32;
                let ch_src = cov.height().max(1) as f32;
                let scale = (target_w / cw_src).max(target_h / ch_src);
                let draw_w = cw_src * scale;
                let draw_h = ch_src * scale;
                let tx = ox + (target_w - draw_w) * 0.5;
                let ty = oy + (target_h - draw_h) * 0.5;
                let paint = PixmapPaint {
                    quality: FilterQuality::Bilinear,
                    ..PixmapPaint::default()
                };
                pm.draw_pixmap(
                    0,
                    0,
                    cov.as_ref(),
                    &paint,
                    Transform::from_scale(scale, scale).post_translate(tx, ty),
                    Some(&mask),
                );
            } else if let Some(r) = Rect::from_xywh(ox, oy, lw + 30.0, chf) {
                let p = gradient_paint(
                    Point::from_xy(ox, oy),
                    Point::from_xy(ox + lw, oy + chf),
                    vec![
                        GradientStop::new(
                            0.0,
                            Rgb(
                                (bg.0 + 0.14).min(1.0),
                                (bg.1 + 0.10).min(1.0),
                                (bg.2 + 0.08).min(1.0),
                            )
                            .to_color(1.0),
                        ),
                        GradientStop::new(1.0, bg.to_color(1.0)),
                    ],
                );
                pm.fill_rect(r, &p, Transform::identity(), Some(&mask));
            }

            if let Some(r) = Rect::from_xywh(ox, oy, lw + 34.0, 56.0) {
                let p = gradient_paint(
                    Point::from_xy(ox, oy),
                    Point::from_xy(ox, oy + 56.0),
                    vec![
                        GradientStop::new(0.0, Color::from_rgba(0.0, 0.0, 0.0, 0.36).unwrap()),
                        GradientStop::new(1.0, Color::from_rgba(0.0, 0.0, 0.0, 0.0).unwrap()),
                    ],
                );
                pm.fill_rect(r, &p, Transform::identity(), Some(&mask));
            }

            if let Some(r) = Rect::from_xywh(ox, oy + chf * 0.40, lw + 34.0, chf * 0.60) {
                let p = gradient_paint(
                    Point::from_xy(ox, oy + chf * 0.40),
                    Point::from_xy(ox, oy + chf),
                    vec![
                        GradientStop::new(0.0, bg.to_color(0.0)),
                        GradientStop::new(0.62, bg.to_color(0.55)),
                        GradientStop::new(1.0, bg.to_color(0.82)),
                    ],
                );
                pm.fill_rect(r, &p, Transform::identity(), Some(&mask));
            }

            if prefs.show_lyrics {
                let fade_start = lw * 0.45;
                let fade_end = lw + 16.0;
                if let Some(r) = Rect::from_xywh(ox + fade_start, oy, cwf - fade_start, chf) {
                    let p = gradient_paint(
                        Point::from_xy(ox + fade_start, oy),
                        Point::from_xy(ox + fade_end, oy),
                        vec![
                            GradientStop::new(0.0, bg.to_color(0.0)),
                            GradientStop::new(0.55, bg.to_color(0.58)),
                            GradientStop::new(0.88, bg.to_color(0.96)),
                            GradientStop::new(1.0, bg.to_color(1.0)),
                        ],
                    );
                    pm.fill_rect(r, &p, Transform::identity(), Some(&mask));
                }
            }
        }

        self.bg_cache = Some(pm);
        self.bg_cache_key = Some(key);
    }

    pub fn render(&mut self, input: &mut UiInput<'_>) -> Option<Pixmap> {
        let cw = Self::card_w(input.prefs);
        let ch = input.prefs.card_h as f32;
        let idle = !input.state.connected || input.state.track.title.is_empty();

        self.hitboxes.clear();
        self.lyric_line_rects.clear();
        self.menu_item_rects.clear();

        self.ensure_bg_cache(input.prefs, input.palette, idle);
        let mut pm = self.bg_cache.clone()?;

        let ox = SHADOW_PAD as f32;
        let oy = SHADOW_PAD as f32;

        if idle {
            self.draw_idle(&mut pm, input, ox, oy, cw, ch);
        } else {
            self.draw_left_panel(&mut pm, input, ox, oy, ch);
            if input.prefs.show_lyrics {
                self.draw_right_panel(&mut pm, input, ox, oy, cw, ch);
            } else {
                self.draw_compact_controls(&mut pm, input, ox, oy, ch);
            }
        }

        // Bottom-right subtle resize grip
        self.draw_resize_grip(&mut pm, input, ox, oy, cw, ch);

        // Crisp 1px inner border
        if let Some(p) = rounded_rect_path(ox + 0.5, oy + 0.5, cw - 1.0, ch - 1.0, CORNER_R) {
            let mut paint = Paint::default();
            paint.set_color(
                Color::from_rgba(1.0, 1.0, 1.0, if input.resizing { 0.18 } else { 0.09 }).unwrap(),
            );
            paint.anti_alias = true;
            let stroke = Stroke {
                width: 1.0,
                ..Stroke::default()
            };
            pm.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
        }

        // Built-in dark glassmorphic right-click menu overlay
        if input.menu.open {
            self.draw_context_menu(&mut pm, input, ox, oy, cw, ch);
        }

        Some(pm)
    }

    fn reg_hit(&mut self, id: &'static str, x: f32, y: f32, w: f32, h: f32) {
        self.hitboxes.insert(id, HitRect { x, y, w, h });
    }

    fn draw_idle(
        &mut self,
        pm: &mut Pixmap,
        input: &UiInput<'_>,
        ox: f32,
        oy: f32,
        cw: f32,
        ch: f32,
    ) {
        self.draw_pin_button(pm, input, ox + 18.0, oy + 18.0);
        let cx = ox + cw * 0.5;
        self.fonts.draw_centered(
            pm,
            "Nothing playing",
            cx,
            oy + ch * 0.5 - 32.0,
            TextStyle::new(19.0, true, input.palette.text, 0.94),
            cw - 48.0,
        );
        self.fonts.draw_centered(
            pm,
            "Play a track in Spotify or Firefox to sync",
            cx,
            oy + ch * 0.5 - 4.0,
            TextStyle::new(13.0, false, input.palette.text_dim, 0.78),
            cw - 48.0,
        );

        let bw = 148.0;
        let bh = 34.0;
        let bx = cx - bw * 0.5;
        let by = oy + ch * 0.5 + 26.0;
        self.reg_hit("launch_spotify", bx, by, bw, bh);
        let hovered = input.hover_id == Some("launch_spotify");
        fill_rounded(
            pm,
            bx,
            by,
            bw,
            bh,
            17.0,
            input
                .palette
                .accent
                .to_color(if hovered { 1.0 } else { 0.88 }),
        );
        self.fonts.draw_centered(
            pm,
            "Open Spotify",
            cx,
            by + 9.0,
            TextStyle::new(13.5, true, input.palette.on_accent, 1.0),
            bw - 12.0,
        );
    }

    fn draw_left_panel(&mut self, pm: &mut Pixmap, input: &UiInput<'_>, ox: f32, oy: f32, ch: f32) {
        let lw = Self::left_w(input.prefs);
        let scale = Self::scale(input.prefs);

        // Top icons
        self.draw_pin_button(pm, input, ox + 18.0, oy + 18.0);
        self.draw_volume_button(pm, input, ox + lw - 64.0, oy + 18.0);
        self.draw_heart_button(pm, input, ox + lw - 34.0, oy + 18.0);

        if input.show_volume_slider {
            self.draw_volume_pill(pm, input, ox + lw - 134.0, oy + 44.0, 114.0, 24.0);
        }

        // Title & artist overlay
        let track = &input.state.track;
        let bar_y = oy + ch - (31.0 * scale.min(1.25)).max(26.0);
        let title_px = (20.0 * scale).clamp(15.0, 30.0);
        let artist_px = (14.5 * scale).clamp(11.5, 20.0);
        let artist_y = bar_y - (44.0 * scale).max(36.0);
        let title_y = artist_y - (28.0 * scale).max(22.0);
        let max_w = (lw - if input.prefs.show_lyrics { 42.0 } else { 84.0 }).max(80.0);

        let title_s = self.fonts.ellipsize(&track.title, title_px, true, max_w);
        self.fonts.draw_line(
            pm,
            &title_s,
            ox + 21.0,
            title_y + 1.0,
            TextStyle::new(title_px, true, Rgb(0.0, 0.0, 0.0), 0.45),
            None,
        );
        self.fonts.draw_line(
            pm,
            &title_s,
            ox + 20.0,
            title_y,
            TextStyle::new(title_px, true, input.palette.text, 1.0),
            None,
        );

        let sub = if track.artist.is_empty() {
            &track.album
        } else {
            &track.artist
        };
        let sub_s = self.fonts.ellipsize(sub, artist_px, false, max_w);
        self.fonts.draw_line(
            pm,
            &sub_s,
            ox + 21.0,
            artist_y + 1.0,
            TextStyle::new(artist_px, false, Rgb(0.0, 0.0, 0.0), 0.40),
            None,
        );
        self.fonts.draw_line(
            pm,
            &sub_s,
            ox + 20.0,
            artist_y,
            TextStyle::new(artist_px, false, input.palette.text, 0.86),
            None,
        );

        // Bottom bar: Prev | Progress | Next
        self.draw_prev_button(pm, input, ox + 24.0, bar_y);
        self.draw_next_button(pm, input, ox + lw - 28.0, bar_y);
        let px = ox + 48.0;
        let pw = (lw - 98.0).max(40.0);
        self.draw_progress_bar(pm, input, px, bar_y, pw);
    }

    fn draw_compact_controls(
        &mut self,
        pm: &mut Pixmap,
        input: &UiInput<'_>,
        ox: f32,
        oy: f32,
        ch: f32,
    ) {
        let lw = Self::left_w(input.prefs);
        let scale = Self::scale(input.prefs);
        let bar_y = oy + ch - (31.0 * scale.min(1.25)).max(26.0);
        self.draw_mic_button(pm, input, ox + lw - 94.0, oy + 18.0, false);
        self.draw_play_circle(
            pm,
            input,
            ox + lw - 38.0,
            bar_y - (54.0 * scale).max(46.0),
            (18.0 * scale.min(1.25)).max(16.0),
        );
    }

    fn draw_right_panel(
        &mut self,
        pm: &mut Pixmap,
        input: &mut UiInput<'_>,
        ox: f32,
        oy: f32,
        cw: f32,
        ch: f32,
    ) {
        let lw = Self::left_w(input.prefs);
        let rx = ox + lw;
        let rw = cw - lw;
        let scale = Self::scale(input.prefs);
        let cy = oy + ch - (33.0 * scale.min(1.25)).max(28.0);
        let play_r = (21.5 * scale.min(1.3)).clamp(18.0, 28.0);

        let lyrics_h = (cy - play_r - (oy + 12.0) - 10.0).max(60.0);
        self.draw_lyrics_viewport(
            pm,
            input,
            rx + 16.0,
            oy + 12.0,
            (rw - 32.0).max(80.0),
            lyrics_h,
        );

        let center_x = rx + rw * 0.43;
        let btn_gap = (rw * 0.195).clamp(44.0, 86.0);
        self.draw_shuffle_button(pm, input, center_x - btn_gap, cy);
        self.draw_play_circle(pm, input, center_x, cy, play_r);
        self.draw_repeat_button(pm, input, center_x + btn_gap, cy);
        self.draw_mic_button(pm, input, rx + rw - 34.0, cy - 8.0, true);
    }

    fn draw_lyrics_viewport(
        &mut self,
        pm: &mut Pixmap,
        input: &mut UiInput<'_>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) {
        let area = HitRect { x, y, w, h };
        self.reg_hit("lyrics_area", x, y, w, h);

        if input.lyrics_loading {
            self.fonts.draw_line(
                pm,
                "loading lyrics…",
                x + 4.0,
                y + h * 0.5 - 8.0,
                TextStyle::new(14.0, false, input.palette.text_dim, 0.55),
                Some((x, y, w, h)),
            );
            return;
        }

        let Some(lyrics) = input.lyrics else {
            self.draw_no_lyrics(pm, input, area, false);
            return;
        };
        if lyrics.lines.is_empty() {
            self.draw_no_lyrics(pm, input, area, lyrics.instrumental);
            return;
        }

        let pos_sec = if input.scrubbing {
            input.state.track.duration_sec() * input.scrub_fraction
        } else {
            input.state.current_position_sec()
        };
        let active_idx = if lyrics.synced {
            lyrics.active_index(pos_sec)
        } else {
            0
        };
        let line_prog = if lyrics.synced {
            lyrics.line_progress(active_idx, pos_sec)
        } else {
            1.0
        };

        let scale = Self::scale(input.prefs);
        let lyric_px = (16.5 * scale).clamp(13.0, 25.0);
        let lh_single = self.fonts.line_height(lyric_px, true);
        let line_gap = (7.5 * scale).max(5.0);

        let cache_key = (
            input.lyrics_ver,
            w.round() as i32,
            (lyric_px * 10.0).round() as i32,
        );
        if self.lyric_cache_key != Some(cache_key) {
            let mut wrapped = Vec::with_capacity(lyrics.lines.len());
            let mut cur_y = 0.0f32;
            for (idx, line) in lyrics.lines.iter().enumerate() {
                let sub_lines = self.fonts.wrap_lines(&line.s, lyric_px, true, w);
                let block_h = (sub_lines.len() as f32) * lh_single;
                wrapped.push(WrappedLyric {
                    idx,
                    lines: sub_lines,
                    y: cur_y,
                    h: block_h,
                    time_sec: line.t,
                });
                cur_y += block_h + line_gap;
            }
            self.lyric_wrapped = wrapped;
            self.lyric_total_y = cur_y;
            self.lyric_cache_key = Some(cache_key);
        }

        let a_idx =
            active_idx.clamp(0, (self.lyric_wrapped.len().saturating_sub(1)) as isize) as usize;
        let active_center_y = self
            .lyric_wrapped
            .get(a_idx)
            .map(|wl| wl.y + wl.h * 0.5)
            .unwrap_or(0.0);

        let mut target_scroll = active_center_y - h * 0.46 + input.lyric_manual_offset;
        if !lyrics.synced {
            target_scroll = input
                .lyric_manual_offset
                .clamp(0.0, (self.lyric_total_y - h).max(0.0));
        }
        *input.lyric_target_scroll_y = target_scroll;

        if (*input.lyric_scroll_y == 0.0 && active_idx > 0)
            || (target_scroll - *input.lyric_scroll_y).abs() <= 0.5
        {
            *input.lyric_scroll_y = target_scroll;
        } else {
            *input.lyric_scroll_y += (target_scroll - *input.lyric_scroll_y) * 0.25;
        }

        let scroll_y = *input.lyric_scroll_y;
        let clip = Some((x, y, w, h));

        for wl in &self.lyric_wrapped {
            let draw_y = y + wl.y - scroll_y;
            if draw_y + wl.h < y - 8.0 {
                continue;
            }
            if draw_y > y + h + 8.0 {
                break;
            }
            if lyrics.synced {
                self.lyric_line_rects
                    .push((draw_y, draw_y + wl.h, wl.time_sec));
            }

            let is_active = lyrics.synced && (wl.idx as isize) == active_idx;
            let is_past = lyrics.synced && (wl.idx as isize) < active_idx;

            for (sub_i, text) in wl.lines.iter().enumerate() {
                let ly = draw_y + (sub_i as f32) * lh_single;
                if is_active {
                    if wl.lines.len() == 1 {
                        self.fonts.draw_line(
                            pm,
                            text,
                            x,
                            ly,
                            TextStyle::new(lyric_px, true, input.palette.text, 0.52),
                            clip,
                        );
                        let sweep = 0.25 + 0.75 * line_prog;
                        self.fonts.draw_line(
                            pm,
                            text,
                            x,
                            ly,
                            TextStyle::new(lyric_px, true, input.palette.text, 1.0),
                            Some((x, y, w * sweep, h)),
                        );
                    } else {
                        self.fonts.draw_line(
                            pm,
                            text,
                            x,
                            ly,
                            TextStyle::new(lyric_px, true, input.palette.text, 1.0),
                            clip,
                        );
                    }
                } else {
                    let alpha = if is_past {
                        0.30
                    } else if lyrics.synced {
                        0.36
                    } else {
                        0.78
                    };
                    self.fonts.draw_line(
                        pm,
                        text,
                        x,
                        ly,
                        TextStyle::new(lyric_px, true, input.palette.text_dim, alpha),
                        clip,
                    );
                }
            }
        }

        let bg = input.palette.bg_dark;
        let fade_h = h * 0.21;
        if let Some(r) = Rect::from_xywh(x, y, w, fade_h) {
            let p = gradient_paint(
                Point::from_xy(x, y),
                Point::from_xy(x, y + fade_h),
                vec![
                    GradientStop::new(0.0, bg.to_color(1.0)),
                    GradientStop::new(1.0, bg.to_color(0.0)),
                ],
            );
            pm.fill_rect(r, &p, Transform::identity(), None);
        }
        if let Some(r) = Rect::from_xywh(x, y + h - fade_h, w, fade_h) {
            let p = gradient_paint(
                Point::from_xy(x, y + h - fade_h),
                Point::from_xy(x, y + h),
                vec![
                    GradientStop::new(0.0, bg.to_color(0.0)),
                    GradientStop::new(1.0, bg.to_color(1.0)),
                ],
            );
            pm.fill_rect(r, &p, Transform::identity(), None);
        }
    }

    fn draw_no_lyrics(
        &self,
        pm: &mut Pixmap,
        input: &UiInput<'_>,
        area: HitRect,
        instrumental: bool,
    ) {
        let HitRect { x, y, w, h } = area;
        let msg = if instrumental {
            "♪ Instrumental"
        } else {
            "♪ No synced lyrics"
        };
        self.fonts.draw_line(
            pm,
            msg,
            x + 4.0,
            y + h * 0.5 - 16.0,
            TextStyle::new(15.5, true, input.palette.text_dim, 0.66),
            Some((x, y, w, h)),
        );
        if !input.state.track.album.is_empty() {
            let alb = self
                .fonts
                .ellipsize(&input.state.track.album, 13.0, false, w - 8.0);
            self.fonts.draw_line(
                pm,
                &alb,
                x + 4.0,
                y + h * 0.5 + 8.0,
                TextStyle::new(13.0, false, input.palette.text_dim, 0.42),
                Some((x, y, w, h)),
            );
        }
    }

    // --- Vector Icons ---

    fn draw_pin_button(&mut self, pm: &mut Pixmap, input: &UiInput<'_>, x: f32, y: f32) {
        self.reg_hit("pin", x - 6.0, y - 6.0, 26.0, 26.0);
        let hovered = input.hover_id == Some("pin");
        if hovered {
            fill_rounded(
                pm,
                x - 5.0,
                y - 5.0,
                24.0,
                24.0,
                6.0,
                Color::from_rgba(1.0, 1.0, 1.0, 0.14).unwrap(),
            );
        }
        let col = if input.prefs.always_on_top {
            input.palette.accent
        } else {
            input.palette.text
        };
        let alpha = if input.prefs.always_on_top || hovered {
            0.95
        } else {
            0.68
        };
        if let Some(p) = rounded_rect_path(x + 1.0, y + 1.0, 12.0, 12.0, 2.0) {
            stroke_path(pm, &p, col.to_color(alpha), 1.5);
        }
        fill_circle(pm, x + 9.5, y + 4.5, 2.0, col.to_color(alpha));
    }

    fn draw_volume_button(&mut self, pm: &mut Pixmap, input: &UiInput<'_>, x: f32, y: f32) {
        self.reg_hit("volume", x - 6.0, y - 6.0, 26.0, 26.0);
        let hovered = input.hover_id == Some("volume") || input.show_volume_slider;
        if hovered {
            fill_rounded(
                pm,
                x - 5.0,
                y - 5.0,
                24.0,
                24.0,
                6.0,
                Color::from_rgba(1.0, 1.0, 1.0, 0.14).unwrap(),
            );
        }
        let col = if input.show_volume_slider {
            input.palette.accent
        } else {
            input.palette.text
        };
        let color = col.to_color(if hovered { 0.95 } else { 0.80 });
        let mut pb = PathBuilder::new();
        pb.move_to(x + 1.0, y + 5.0);
        pb.line_to(x + 4.5, y + 5.0);
        pb.line_to(x + 8.5, y + 1.5);
        pb.line_to(x + 8.5, y + 12.5);
        pb.line_to(x + 4.5, y + 9.0);
        pb.line_to(x + 1.0, y + 9.0);
        pb.close();
        if let Some(p) = pb.finish() {
            stroke_path(pm, &p, color, 1.5);
        }
        if input.state.volume > 0.02 {
            if let Some(p) = arc_path(x + 8.5, y + 7.0, 3.2, -0.75, 0.75) {
                stroke_path(pm, &p, color, 1.5);
            }
        }
        if input.state.volume > 0.45 {
            if let Some(p) = arc_path(x + 8.5, y + 7.0, 5.8, -0.75, 0.75) {
                stroke_path(pm, &p, color, 1.5);
            }
        }
    }

    fn draw_volume_pill(
        &mut self,
        pm: &mut Pixmap,
        input: &UiInput<'_>,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) {
        self.reg_hit("vol_bar", x, y, w, h);
        fill_rounded(
            pm,
            x,
            y,
            w,
            h,
            h * 0.5,
            input.palette.bg_dark.to_color(0.95),
        );
        if let Some(p) = rounded_rect_path(x, y, w, h, h * 0.5) {
            stroke_path(pm, &p, Color::from_rgba(1.0, 1.0, 1.0, 0.16).unwrap(), 1.0);
        }
        let pad = 10.0;
        let tx = x + pad;
        let tw = w - pad * 2.0;
        let ty = y + h * 0.5;
        fill_rounded(
            pm,
            tx,
            ty - 2.0,
            tw,
            4.0,
            2.0,
            Color::from_rgba(1.0, 1.0, 1.0, 0.22).unwrap(),
        );
        let fw = (tw * input.state.volume as f32).max(4.0);
        fill_rounded(
            pm,
            tx,
            ty - 2.0,
            fw,
            4.0,
            2.0,
            input.palette.accent.to_color(1.0),
        );
        fill_circle(pm, tx + fw, ty, 4.5, input.palette.text.to_color(1.0));
    }

    fn draw_heart_button(&mut self, pm: &mut Pixmap, input: &UiInput<'_>, x: f32, y: f32) {
        self.reg_hit("heart", x - 6.0, y - 6.0, 26.0, 26.0);
        let hovered = input.hover_id == Some("heart");
        let liked = input.favorites.contains(&input.state.track.key());
        if hovered {
            fill_rounded(
                pm,
                x - 5.0,
                y - 5.0,
                24.0,
                24.0,
                6.0,
                Color::from_rgba(1.0, 1.0, 1.0, 0.14).unwrap(),
            );
        }
        let cx = x + 7.5;
        let cy = y + 7.5;
        let mut pb = PathBuilder::new();
        pb.move_to(cx, cy + 5.5);
        pb.cubic_to(cx - 8.5, cy + 0.5, cx - 7.5, cy - 6.0, cx - 3.2, cy - 5.5);
        pb.cubic_to(cx - 1.0, cy - 5.2, cx, cy - 3.2, cx, cy - 2.4);
        pb.cubic_to(cx, cy - 3.2, cx + 1.0, cy - 5.2, cx + 3.2, cy - 5.5);
        pb.cubic_to(cx + 7.5, cy - 6.0, cx + 8.5, cy + 0.5, cx, cy + 5.5);
        pb.close();
        if let Some(p) = pb.finish() {
            if liked {
                let mut paint = Paint::default();
                paint.set_color(input.palette.accent.to_color(1.0));
                paint.anti_alias = true;
                pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            } else {
                stroke_path(
                    pm,
                    &p,
                    input
                        .palette
                        .text
                        .to_color(if hovered { 0.95 } else { 0.80 }),
                    1.5,
                );
            }
        }
    }

    fn draw_prev_button(&mut self, pm: &mut Pixmap, input: &UiInput<'_>, cx: f32, cy: f32) {
        self.reg_hit("prev", cx - 13.0, cy - 13.0, 26.0, 26.0);
        let hovered = input.hover_id == Some("prev");
        let color = input
            .palette
            .text
            .to_color(if hovered { 1.0 } else { 0.78 });
        let mut pb = PathBuilder::new();
        pb.move_to(cx - 5.5, cy - 5.5);
        pb.line_to(cx - 5.5, cy + 5.5);
        pb.move_to(cx + 5.0, cy - 5.5);
        pb.line_to(cx - 3.5, cy);
        pb.line_to(cx + 5.0, cy + 5.5);
        pb.close();
        if let Some(p) = pb.finish() {
            stroke_path(pm, &p, color, 1.6);
        }
    }

    fn draw_next_button(&mut self, pm: &mut Pixmap, input: &UiInput<'_>, cx: f32, cy: f32) {
        self.reg_hit("next", cx - 13.0, cy - 13.0, 26.0, 26.0);
        let hovered = input.hover_id == Some("next");
        let color = input
            .palette
            .text
            .to_color(if hovered { 1.0 } else { 0.78 });
        let mut pb = PathBuilder::new();
        pb.move_to(cx - 5.0, cy - 5.5);
        pb.line_to(cx + 3.5, cy);
        pb.line_to(cx - 5.0, cy + 5.5);
        pb.close();
        pb.move_to(cx + 5.5, cy - 5.5);
        pb.line_to(cx + 5.5, cy + 5.5);
        if let Some(p) = pb.finish() {
            stroke_path(pm, &p, color, 1.6);
        }
    }

    fn draw_progress_bar(&mut self, pm: &mut Pixmap, input: &UiInput<'_>, x: f32, cy: f32, w: f32) {
        self.reg_hit("progress", x - 4.0, cy - 12.0, w + 8.0, 24.0);
        let active = input.hover_id == Some("progress") || input.scrubbing;
        let bar_h = if active { 6.0 } else { 4.5 };

        let dur = input.state.track.duration_sec();
        let frac = if input.scrubbing {
            input.scrub_fraction as f32
        } else if dur > 0.0 {
            (input.state.current_position_sec() / dur).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };

        fill_rounded(
            pm,
            x,
            cy - bar_h * 0.5,
            w,
            bar_h,
            bar_h * 0.5,
            Color::from_rgba(1.0, 1.0, 1.0, 0.28).unwrap(),
        );
        let fill_w = if frac > 0.0 {
            (w * frac).max(bar_h)
        } else {
            0.0
        };
        if fill_w > 0.0 {
            fill_rounded(
                pm,
                x,
                cy - bar_h * 0.5,
                fill_w,
                bar_h,
                bar_h * 0.5,
                input.palette.accent.to_color(1.0),
            );
        }
        if active {
            fill_circle(pm, x + w * frac, cy, 5.0, input.palette.text.to_color(1.0));
            if dur > 0.0 {
                let ts = format!(
                    "{} / {}",
                    format_mmss(dur * f64::from(frac)),
                    format_mmss(dur)
                );
                self.fonts.draw_centered(
                    pm,
                    &ts,
                    x + w * 0.5,
                    cy - 22.0,
                    TextStyle::new(11.5, false, input.palette.text, 0.85),
                    w,
                );
            }
        }
    }

    fn draw_play_circle(
        &mut self,
        pm: &mut Pixmap,
        input: &UiInput<'_>,
        cx: f32,
        cy: f32,
        radius: f32,
    ) {
        self.reg_hit("play", cx - radius, cy - radius, radius * 2.0, radius * 2.0);
        let hovered = input.hover_id == Some("play");
        let r = radius + if hovered { 1.2 } else { 0.0 };
        let acc = input.palette.accent;
        let fill_col = if hovered {
            Rgb(
                (acc.0 + 0.06).min(1.0),
                (acc.1 + 0.06).min(1.0),
                (acc.2 + 0.06).min(1.0),
            )
        } else {
            acc
        };
        fill_circle(pm, cx, cy, r, fill_col.to_color(1.0));

        let fg = input.palette.on_accent.to_color(1.0);
        if input.state.is_playing() {
            let bw = 3.2;
            let bh = 13.0;
            let gap = 3.0;
            fill_rounded(pm, cx - gap * 0.5 - bw, cy - bh * 0.5, bw, bh, 1.4, fg);
            fill_rounded(pm, cx + gap * 0.5, cy - bh * 0.5, bw, bh, 1.4, fg);
        } else {
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 4.5, cy - 7.0);
            pb.line_to(cx + 7.5, cy);
            pb.line_to(cx - 4.5, cy + 7.0);
            pb.close();
            if let Some(p) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(fg);
                paint.anti_alias = true;
                pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }
    }

    fn draw_shuffle_button(&mut self, pm: &mut Pixmap, input: &UiInput<'_>, cx: f32, cy: f32) {
        self.reg_hit("shuffle", cx - 15.0, cy - 15.0, 30.0, 30.0);
        let hovered = input.hover_id == Some("shuffle");
        let active = input.state.shuffle;
        let col = if active {
            input.palette.accent
        } else {
            input.palette.text
        };
        let color = col.to_color(if active || hovered { 1.0 } else { 0.65 });

        let mut pb = PathBuilder::new();
        pb.move_to(cx - 7.5, cy - 4.5);
        pb.line_to(cx - 3.5, cy - 4.5);
        pb.line_to(cx + 3.5, cy + 4.5);
        pb.line_to(cx + 7.5, cy + 4.5);

        pb.move_to(cx - 7.5, cy + 4.5);
        pb.line_to(cx - 3.5, cy + 4.5);
        pb.line_to(cx + 3.5, cy - 4.5);
        pb.line_to(cx + 7.5, cy - 4.5);

        for ay in [-4.5, 4.5] {
            pb.move_to(cx + 5.2, cy + ay - 2.3);
            pb.line_to(cx + 7.8, cy + ay);
            pb.line_to(cx + 5.2, cy + ay + 2.3);
        }
        if let Some(p) = pb.finish() {
            stroke_path(pm, &p, color, 1.6);
        }
        if active {
            fill_circle(pm, cx, cy + 10.5, 1.7, color);
        }
    }

    fn draw_repeat_button(&mut self, pm: &mut Pixmap, input: &UiInput<'_>, cx: f32, cy: f32) {
        self.reg_hit("repeat", cx - 15.0, cy - 15.0, 30.0, 30.0);
        let hovered = input.hover_id == Some("repeat");
        let loop_st = input.state.loop_status.as_str();
        let active = loop_st == "Playlist" || loop_st == "Track";
        let col = if active {
            input.palette.accent
        } else {
            input.palette.text
        };
        let color = col.to_color(if active || hovered { 1.0 } else { 0.65 });

        let mut pb = PathBuilder::new();
        pb.move_to(cx - 7.0, cy - 1.5);
        pb.line_to(cx - 7.0, cy - 4.5);
        pb.line_to(cx - 5.0, cy - 5.5);
        pb.line_to(cx + 6.5, cy - 5.5);
        pb.move_to(cx + 4.2, cy - 7.8);
        pb.line_to(cx + 6.8, cy - 5.5);
        pb.line_to(cx + 4.2, cy - 3.2);

        pb.move_to(cx + 7.0, cy + 1.5);
        pb.line_to(cx + 7.0, cy + 4.5);
        pb.line_to(cx + 5.0, cy + 5.5);
        pb.line_to(cx - 6.5, cy + 5.5);
        pb.move_to(cx - 4.2, cy + 3.2);
        pb.line_to(cx - 6.8, cy + 5.5);
        pb.line_to(cx - 4.2, cy + 7.8);
        if let Some(p) = pb.finish() {
            stroke_path(pm, &p, color, 1.6);
        }

        if loop_st == "Track" {
            self.fonts.draw_centered(
                pm,
                "1",
                cx,
                cy - 5.0,
                TextStyle::new(10.0, true, col, 1.0),
                14.0,
            );
        } else if active {
            fill_circle(pm, cx, cy + 10.5, 1.7, color);
        }
    }

    fn draw_mic_button(
        &mut self,
        pm: &mut Pixmap,
        input: &UiInput<'_>,
        x: f32,
        y: f32,
        active: bool,
    ) {
        self.reg_hit("mic", x - 6.0, y - 6.0, 26.0, 28.0);
        let hovered = input.hover_id == Some("mic");
        let col = if active {
            input.palette.accent
        } else {
            input.palette.text
        };
        let color = col.to_color(if active || hovered { 1.0 } else { 0.72 });
        let cx = x + 7.0;
        if let Some(p) = rounded_rect_path(cx - 3.0, y + 0.5, 6.0, 9.0, 3.0) {
            stroke_path(pm, &p, color, 1.5);
        }
        if let Some(p) = arc_path(cx, y + 6.5, 5.5, 0.15, PI - 0.15) {
            stroke_path(pm, &p, color, 1.5);
        }
        let mut pb = PathBuilder::new();
        pb.move_to(cx, y + 12.0);
        pb.line_to(cx, y + 15.2);
        pb.move_to(cx - 3.0, y + 15.2);
        pb.line_to(cx + 3.0, y + 15.2);
        if let Some(p) = pb.finish() {
            stroke_path(pm, &p, color, 1.5);
        }
    }

    fn draw_resize_grip(
        &self,
        pm: &mut Pixmap,
        input: &UiInput<'_>,
        ox: f32,
        oy: f32,
        cw: f32,
        ch: f32,
    ) {
        let active = input.resizing || input.hover_resize;
        let color = input
            .palette
            .text
            .to_color(if active { 0.55 } else { 0.16 });
        let mut pb = PathBuilder::new();
        for offset in [6.5f32, 11.0] {
            pb.move_to(ox + cw - offset, oy + ch - 3.5);
            pb.line_to(ox + cw - 3.5, oy + ch - offset);
        }
        if let Some(p) = pb.finish() {
            stroke_path(pm, &p, color, 1.3);
        }
    }

    fn draw_context_menu(
        &mut self,
        pm: &mut Pixmap,
        input: &UiInput<'_>,
        ox: f32,
        oy: f32,
        cw: f32,
        ch: f32,
    ) {
        let menu = input.menu;
        let row_h = 22.0f32;
        let pad_y = 6.0f32;
        let mw = 196.0f32;
        let mh = (menu.items.len() as f32) * row_h + pad_y * 2.0;
        let mx = menu.x.clamp(ox + 6.0, (ox + cw - mw - 6.0).max(ox + 6.0));
        let my = menu.y.clamp(oy + 6.0, (oy + ch - mh - 6.0).max(oy + 6.0));

        // Menu backdrop + border
        fill_rounded(
            pm,
            mx + 2.0,
            my + 3.0,
            mw,
            mh,
            10.0,
            Color::from_rgba(0.0, 0.0, 0.0, 0.45).unwrap(),
        );
        fill_rounded(
            pm,
            mx,
            my,
            mw,
            mh,
            10.0,
            input.palette.bg_dark.to_color(0.97),
        );
        if let Some(p) = rounded_rect_path(mx + 0.5, my + 0.5, mw - 1.0, mh - 1.0, 10.0) {
            stroke_path(pm, &p, Color::from_rgba(1.0, 1.0, 1.0, 0.18).unwrap(), 1.0);
        }

        for (i, (label, checked, action)) in menu.items.iter().enumerate() {
            let ry = my + pad_y + (i as f32) * row_h;
            let rect = HitRect {
                x: mx + 4.0,
                y: ry,
                w: mw - 8.0,
                h: row_h,
            };
            self.menu_item_rects.push((rect, *action));

            if menu.hovered == Some(i) {
                fill_rounded(
                    pm,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    6.0,
                    input.palette.accent.to_color(0.24),
                );
            }

            if let Some(is_on) = checked {
                let mark = if *is_on { "●" } else { "○" };
                let col = if *is_on {
                    input.palette.accent
                } else {
                    input.palette.text_dim
                };
                self.fonts.draw_line(
                    pm,
                    mark,
                    mx + 12.0,
                    ry + 4.0,
                    TextStyle::new(11.5, false, col, 0.95),
                    None,
                );
            }

            self.fonts.draw_line(
                pm,
                label,
                mx + 28.0,
                ry + 4.0,
                TextStyle::new(12.5, false, input.palette.text, 0.95),
                Some((mx, ry, mw - 8.0, row_h)),
            );
        }
    }
}

/// Convert premultiplied RGBA (tiny-skia) -> premultiplied BGRA (X11 32-bit TrueColor ZPixmap).
#[cfg(not(target_os = "macos"))]
pub fn rgba_to_bgra(src: &[u8], dst: &mut Vec<u8>) {
    dst.resize(src.len(), 0);
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
}

fn gradient_paint(start: Point, end: Point, stops: Vec<GradientStop>) -> Paint<'static> {
    Paint {
        shader: LinearGradient::new(start, end, stops, SpreadMode::Pad, Transform::identity())
            .unwrap(),
        ..Paint::default()
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w * 0.5).min(h * 0.5);
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn arc_path(cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> Option<Path> {
    let steps = 16;
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = a0 + (a1 - a0) * t;
        let px = cx + r * a.cos();
        let py = cy + r * a.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.finish()
}

fn fill_rounded(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
    if let Some(p) = rounded_rect_path(x, y, w, h, r) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn fill_circle(pm: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color) {
    if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn stroke_path(pm: &mut Pixmap, path: &Path, color: Color, width: f32) {
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pm.stroke_path(path, &paint, &stroke, Transform::identity(), None);
}

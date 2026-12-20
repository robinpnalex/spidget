use ab_glyph::{Font, FontVec, Glyph, PxScale, ScaleFont};
use tiny_skia::Pixmap;

use crate::colors::Rgb;

#[derive(Clone, Copy, Debug)]
pub struct TextStyle {
    pub px: f32,
    pub bold: bool,
    pub color: Rgb,
    pub alpha: f32,
}

impl TextStyle {
    pub fn new(px: f32, bold: bool, color: Rgb, alpha: f32) -> Self {
        Self {
            px,
            bold,
            color,
            alpha,
        }
    }
}

pub struct Fonts {
    bold: FontVec,
    regular: FontVec,
    fallback_bold: Option<FontVec>,
    fallback_regular: Option<FontVec>,
}

impl Fonts {
    pub fn load() -> anyhow::Result<Self> {
        #[cfg(target_os = "linux")]
        let (bold_paths, reg_paths, fb_bold_path, fb_reg_path): (
            &[&str],
            &[&str],
            &str,
            &str,
        ) = (
            &[
                "/usr/share/fonts/opentype/fira/FiraSans-Bold.otf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
                "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
            ],
            &[
                "/usr/share/fonts/opentype/fira/FiraSans-Regular.otf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
            ],
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        );

        #[cfg(target_os = "macos")]
        let (bold_paths, reg_paths, fb_bold_path, fb_reg_path): (
            &[&str],
            &[&str],
            &str,
            &str,
        ) = (
            &[
                "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
                "/System/Library/Fonts/SFNS.ttf",
                "/System/Library/Fonts/HelveticaNeue.ttc",
                "/System/Library/Fonts/Helvetica.ttc",
            ],
            &[
                "/System/Library/Fonts/Supplemental/Arial.ttf",
                "/System/Library/Fonts/SFNS.ttf",
                "/System/Library/Fonts/HelveticaNeue.ttc",
                "/System/Library/Fonts/Helvetica.ttc",
            ],
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        );

        #[cfg(target_os = "windows")]
        let (bold_paths, reg_paths, fb_bold_path, fb_reg_path): (
            &[&str],
            &[&str],
            &str,
            &str,
        ) = (
            &[
                r"C:\Windows\Fonts\segoeuib.ttf",
                r"C:\Windows\Fonts\arialbd.ttf",
            ],
            &[
                r"C:\Windows\Fonts\segoeui.ttf",
                r"C:\Windows\Fonts\arial.ttf",
            ],
            r"C:\Windows\Fonts\seguisym.ttf",
            r"C:\Windows\Fonts\seguisym.ttf",
        );

        let bold = load_first(bold_paths)?;
        let regular = load_first(reg_paths)?;
        let fallback_bold = load_font_file(fb_bold_path);
        let fallback_regular = load_font_file(fb_reg_path);
        Ok(Self {
            bold,
            regular,
            fallback_bold,
            fallback_regular,
        })
    }

    fn pick_font(&self, bold: bool, ch: char) -> &FontVec {
        let primary = if bold { &self.bold } else { &self.regular };
        if primary.glyph_id(ch).0 != 0 {
            return primary;
        }
        let fallback = if bold {
            self.fallback_bold.as_ref()
        } else {
            self.fallback_regular.as_ref()
        };
        if let Some(fb) = fallback {
            if fb.glyph_id(ch).0 != 0 {
                return fb;
            }
        }
        primary
    }

    pub fn measure_width(&self, text: &str, px: f32, bold: bool) -> f32 {
        let scale = PxScale::from(px);
        let mut x = 0.0f32;
        let mut prev_id = None;
        for ch in text.chars() {
            let font = self.pick_font(bold, ch);
            let sf = font.as_scaled(scale);
            let gid = sf.glyph_id(ch);
            if let Some(prev) = prev_id {
                x += sf.kern(prev, gid);
            }
            x += sf.h_advance(gid);
            prev_id = Some(gid);
        }
        x
    }

    pub fn line_height(&self, px: f32, bold: bool) -> f32 {
        let font = if bold { &self.bold } else { &self.regular };
        let sf = font.as_scaled(PxScale::from(px));
        (sf.ascent() - sf.descent() + sf.line_gap()).max(px * 1.15)
    }

    pub fn ellipsize(&self, text: &str, px: f32, bold: bool, max_w: f32) -> String {
        if self.measure_width(text, px, bold) <= max_w {
            return text.to_string();
        }
        let ellipsis = "…";
        let ell_w = self.measure_width(ellipsis, px, bold);
        let budget = (max_w - ell_w).max(0.0);
        let mut out = String::new();
        let mut w = 0.0f32;
        for ch in text.chars() {
            let cw = self.measure_width(&ch.to_string(), px, bold);
            if w + cw > budget {
                break;
            }
            out.push(ch);
            w += cw;
        }
        out.push_str(ellipsis);
        out
    }

    pub fn wrap_lines(&self, text: &str, px: f32, bold: bool, max_w: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut current = String::new();
        for word in text.split_whitespace() {
            let cand = if current.is_empty() {
                word.to_string()
            } else {
                format!("{current} {word}")
            };
            if self.measure_width(&cand, px, bold) <= max_w || current.is_empty() {
                current = cand;
            } else {
                lines.push(current);
                current = word.to_string();
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
        if lines.is_empty() {
            lines.push(String::new());
        }
        lines
    }

    pub fn draw_line(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        y: f32,
        style: TextStyle,
        clip: Option<(f32, f32, f32, f32)>,
    ) {
        if text.is_empty() || style.alpha <= 0.001 {
            return;
        }
        let scale = PxScale::from(style.px);
        let base_font = if style.bold {
            &self.bold
        } else {
            &self.regular
        };
        let baseline_y = y + base_font.as_scaled(scale).ascent();

        let (cr, cg, cb) = style.color.to_u8();
        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;
        let (clip_x0, clip_y0, clip_x1, clip_y1) = match clip {
            Some((cx, cy, cw, ch)) => (
                (cx.floor() as i32).max(0),
                (cy.floor() as i32).max(0),
                (cx + cw).ceil() as i32,
                (cy + ch).ceil() as i32,
            ),
            None => (0, 0, pw, ph),
        };
        let clip_x1 = clip_x1.min(pw);
        let clip_y1 = clip_y1.min(ph);
        if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
            return;
        }

        let data = pixmap.data_mut();
        let mut cursor_x = x;
        let mut prev_id = None;

        for ch in text.chars() {
            let font = self.pick_font(style.bold, ch);
            let sf = font.as_scaled(scale);
            let gid = sf.glyph_id(ch);
            if let Some(prev) = prev_id {
                cursor_x += sf.kern(prev, gid);
            }
            let glyph = Glyph {
                id: gid,
                scale,
                position: ab_glyph::point(cursor_x, baseline_y),
            };
            cursor_x += sf.h_advance(gid);
            prev_id = Some(gid);

            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                let gx0 = bounds.min.x.floor() as i32;
                let gy0 = bounds.min.y.floor() as i32;
                outlined.draw(|rx, ry, cov| {
                    let a = cov * style.alpha;
                    if a <= 0.003 {
                        return;
                    }
                    let px_x = gx0 + rx as i32;
                    let px_y = gy0 + ry as i32;
                    if px_x < clip_x0 || px_x >= clip_x1 || px_y < clip_y0 || px_y >= clip_y1 {
                        return;
                    }
                    let idx = ((px_y * pw + px_x) * 4) as usize;
                    let sa = a.clamp(0.0, 1.0);
                    let inv = 1.0 - sa;
                    let dr = f32::from(data[idx]);
                    let dg = f32::from(data[idx + 1]);
                    let db = f32::from(data[idx + 2]);
                    let da = f32::from(data[idx + 3]);

                    data[idx] = (f32::from(cr) * sa + dr * inv).round().min(255.0) as u8;
                    data[idx + 1] = (f32::from(cg) * sa + dg * inv).round().min(255.0) as u8;
                    data[idx + 2] = (f32::from(cb) * sa + db * inv).round().min(255.0) as u8;
                    data[idx + 3] = (255.0 * sa + da * inv).round().min(255.0) as u8;
                });
            }
        }
    }

    pub fn draw_centered(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        center_x: f32,
        y: f32,
        style: TextStyle,
        max_w: f32,
    ) {
        let s = self.ellipsize(text, style.px, style.bold, max_w);
        let tw = self.measure_width(&s, style.px, style.bold);
        self.draw_line(pixmap, &s, center_x - tw * 0.5, y, style, None);
    }
}

fn load_font_file(path: &str) -> Option<FontVec> {
    let bytes = std::fs::read(path).ok()?;
    FontVec::try_from_vec(bytes.clone())
        .ok()
        .or_else(|| FontVec::try_from_vec_and_index(bytes, 0).ok())
}

fn load_first(paths: &[&str]) -> anyhow::Result<FontVec> {
    for p in paths {
        if let Some(font) = load_font_file(p) {
            return Ok(font);
        }
    }
    anyhow::bail!("Could not find a system font in {:?}", paths)
}

use image::DynamicImage;

#[derive(Clone, Copy, Debug)]
pub struct Rgb(pub f32, pub f32, pub f32);

impl Rgb {
    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self(
            self.0 + (other.0 - self.0) * t,
            self.1 + (other.1 - self.1) * t,
            self.2 + (other.2 - self.2) * t,
        )
    }

    pub fn to_color(self, alpha: f32) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba(
            self.0.clamp(0.0, 1.0),
            self.1.clamp(0.0, 1.0),
            self.2.clamp(0.0, 1.0),
            alpha.clamp(0.0, 1.0),
        )
        .unwrap_or(tiny_skia::Color::WHITE)
    }

    pub fn to_u8(self) -> (u8, u8, u8) {
        (
            (self.0.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.1.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.2.clamp(0.0, 1.0) * 255.0).round() as u8,
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg_dark: Rgb,
    pub accent: Rgb,
    pub on_accent: Rgb,
    pub text: Rgb,
    pub text_dim: Rgb,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            bg_dark: Rgb(0.145, 0.086, 0.075),
            accent: Rgb(0.863, 0.580, 0.478),
            on_accent: Rgb(0.145, 0.086, 0.075),
            text: Rgb(0.985, 0.975, 0.965),
            text_dim: Rgb(0.76, 0.67, 0.63),
        }
    }
}

impl Palette {
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            bg_dark: self.bg_dark.lerp(other.bg_dark, t),
            accent: self.accent.lerp(other.accent, t),
            on_accent: self.on_accent.lerp(other.on_accent, t),
            text: self.text.lerp(other.text, t),
            text_dim: self.text_dim.lerp(other.text_dim, t),
        }
    }

    pub fn max_diff(self, other: Self) -> f32 {
        let d = [
            (self.bg_dark.0 - other.bg_dark.0).abs(),
            (self.bg_dark.1 - other.bg_dark.1).abs(),
            (self.bg_dark.2 - other.bg_dark.2).abs(),
            (self.accent.0 - other.accent.0).abs(),
            (self.accent.1 - other.accent.1).abs(),
            (self.accent.2 - other.accent.2).abs(),
        ];
        d.into_iter().fold(0.0_f32, f32::max)
    }
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    if (max - min).abs() < 1e-6 {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() < 1e-6 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-6 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> Rgb {
    if s <= 1e-6 {
        return Rgb(l, l, l);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue2rgb = |mut t: f32| -> f32 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    Rgb(hue2rgb(h + 1.0 / 3.0), hue2rgb(h), hue2rgb(h - 1.0 / 3.0))
}

/// Quantize into 24 hue buckets + neutral bucket to pick rich bg_dark & vibrant accent.
pub fn extract_palette(img: &DynamicImage) -> Palette {
    let small = img.thumbnail(48, 48).to_rgb8();
    let total_px = (small.width() * small.height()).max(1) as f32;

    // 24 hue bins: (count, sum_r, sum_g, sum_b, sum_s, sum_l)
    let mut bins = [(0u32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32); 24];
    for p in small.pixels() {
        let r = f32::from(p[0]) / 255.0;
        let g = f32::from(p[1]) / 255.0;
        let b = f32::from(p[2]) / 255.0;
        let (h, s, l) = rgb_to_hsl(r, g, b);
        let idx = ((h * 24.0).floor() as usize) % 24;
        let bin = &mut bins[idx];
        bin.0 += 1;
        bin.1 += r;
        bin.2 += g;
        bin.3 += b;
        bin.4 += s;
        bin.5 += l;
    }

    let mut best_bg_score = -1.0f32;
    let mut best_bg_hsl = (0.04f32, 0.30f32, 0.12f32);
    let mut best_acc_score = -1.0f32;
    let mut best_acc_hsl = (0.04f32, 0.55f32, 0.66f32);

    for (count, sr, sg, sb, ss, sl) in bins {
        if count == 0 {
            continue;
        }
        let c = count as f32;
        let weight = c / total_px;
        let (h, _, _) = rgb_to_hsl(sr / c, sg / c, sb / c);
        let s = ss / c;
        let l = sl / c;

        let bg_score = weight * (0.35 + s * 1.5) * (1.0 - (l - 0.35).abs());
        if bg_score > best_bg_score {
            best_bg_score = bg_score;
            best_bg_hsl = (h, s, l);
        }

        let acc_score = s.powf(1.35) * (0.35 + weight) * (1.0 - (l - 0.55).abs() * 1.1);
        if acc_score > best_acc_score {
            best_acc_score = acc_score;
            best_acc_hsl = (h, s, l);
        }
    }

    let bg_dark = hsl_to_rgb(
        best_bg_hsl.0,
        (best_bg_hsl.1 * 0.65).clamp(0.12, 0.42),
        0.11,
    );
    let accent = if best_acc_hsl.1 < 0.12 {
        Rgb(0.82, 0.80, 0.78)
    } else {
        hsl_to_rgb(
            best_acc_hsl.0,
            best_acc_hsl.1.clamp(0.40, 0.72),
            best_acc_hsl.2.clamp(0.60, 0.74),
        )
    };
    let text_dim = hsl_to_rgb(
        best_bg_hsl.0,
        (best_bg_hsl.1 * 0.22).clamp(0.04, 0.18),
        0.72,
    );

    Palette {
        bg_dark,
        accent,
        on_accent: bg_dark,
        text: Rgb(0.985, 0.975, 0.965),
        text_dim,
    }
}

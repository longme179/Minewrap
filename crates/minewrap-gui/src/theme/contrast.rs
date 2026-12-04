//! WCAG 2.1 contrast ratio, sRGB luminance, and color blending helpers.

/// RGB color tuple (0..=255 per channel).
pub type Rgb = (u8, u8, u8);

/// Parse a `#RRGGBB`, `#RRGGBBAA`, or `RRGGBB` hex string into `(r, g, b)`.
pub fn parse_hex(hex: &str) -> Option<Rgb> {
    let s = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if s.len() != 6 && s.len() != 8 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Format an `Rgb` tuple as `#RRGGBB`.
pub fn to_hex((r, g, b): Rgb) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Convert an sRGB channel (0..=255) to linear light (0.0..=1.0).
pub fn srgb_to_linear(channel: u8) -> f64 {
    let c = f64::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert a linear light component (0.0..=1.0) back to sRGB (0..=255).
pub fn linear_to_srgb(linear: f64) -> u8 {
    let c = linear.clamp(0.0, 1.0);
    let srgb = if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0).round().clamp(0.0, 255.0) as u8
}

/// WCAG 2.1 relative luminance in `0.0..=1.0`.
pub fn relative_luminance((r, g, b): Rgb) -> f64 {
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

/// WCAG 2.1 contrast ratio between `fg` and `bg` (`1.0..=21.0`).
pub fn contrast_ratio(fg: Rgb, bg: Rgb) -> f32 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    ((hi + 0.05) / (lo + 0.05)) as f32
}

/// Linearly blend `overlay` over `base` by `alpha` (`0.0..=1.0`).
pub fn blend(base: Rgb, overlay: Rgb, alpha: f32) -> Rgb {
    let a = f64::from(alpha.clamp(0.0, 1.0));
    let inv = 1.0 - a;
    let r = (f64::from(base.0) * inv + f64::from(overlay.0) * a).round() as u8;
    let g = (f64::from(base.1) * inv + f64::from(overlay.1) * a).round() as u8;
    let b = (f64::from(base.2) * inv + f64::from(overlay.2) * a).round() as u8;
    (r, g, b)
}

/// Pick either `dark_text` or `light_text` depending on which achieves higher
/// WCAG contrast against `bg`.
pub fn best_on_color(bg: Rgb, dark_text: Rgb, light_text: Rgb) -> Rgb {
    if contrast_ratio(dark_text, bg) >= contrast_ratio(light_text, bg) {
        dark_text
    } else {
        light_text
    }
}

/// Nudge `fg` toward black or white until `contrast_ratio(fg, bg) >= min_ratio`.
pub fn ensure_contrast(fg: Rgb, bg: Rgb, min_ratio: f32) -> Rgb {
    if contrast_ratio(fg, bg) >= min_ratio {
        return fg;
    }
    let bg_lum = relative_luminance(bg);
    let target = if bg_lum > 0.179 {
        (0, 0, 0)
    } else {
        (255, 255, 255)
    };
    for step in 1..=40 {
        let alpha = step as f32 / 40.0;
        let candidate = blend(fg, target, alpha);
        if contrast_ratio(candidate, bg) >= min_ratio {
            return candidate;
        }
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_on_white_is_21_to_1() {
        let ratio = contrast_ratio((0, 0, 0), (255, 255, 255));
        assert!((ratio - 21.0).abs() < 0.01);
    }

    #[test]
    fn parse_hex_handles_prefixes_and_alpha() {
        assert_eq!(parse_hex("#22c55e"), Some((0x22, 0xc5, 0x5e)));
        assert_eq!(parse_hex("0f172a"), Some((0x0f, 0x17, 0x2a)));
        assert_eq!(parse_hex("#1e1e2eff"), Some((0x1e, 0x1e, 0x2e)));
        assert_eq!(parse_hex("bad"), None);
    }

    #[test]
    fn ensure_contrast_reaches_aa() {
        let fg = (100, 110, 120);
        let bg = (80, 85, 95);
        let adjusted = ensure_contrast(fg, bg, 4.5);
        assert!(contrast_ratio(adjusted, bg) >= 4.5);
    }
}

//! Pure-Rust perceptual HCT (Hue, Chroma, Tone) color math and Material 3
//! dynamic seed scheme generator (zero external crate dependencies).
//!
//! Uses CIELAB L* for perceptual Tone (`0.0..=100.0`) and CIELCh (a*, b* polar
//! coordinates) for Hue (`0.0..360.0`) and Chroma, with binary-search gamut
//! mapping so every generated tone stays inside sRGB.

use crate::theme::contrast::{
    Rgb, blend, contrast_ratio, ensure_contrast, linear_to_srgb, parse_hex, srgb_to_linear,
};
use crate::theme::{ContrastLevel, ResolvedTheme, SchemeVariant};

/// A perceptual color in Hue (`0..360`), Chroma (`0..~130`), Tone (`0..=100`).
#[derive(Debug, Clone, Copy)]
pub struct Hct {
    pub hue: f64,
    pub chroma: f64,
    pub tone: f64,
}

impl Hct {
    /// Construct an HCT color from sRGB.
    pub fn from_rgb((r, g, b): Rgb) -> Self {
        let (l, a, bb) = rgb_to_lab((r, g, b));
        let chroma = (a * a + bb * bb).sqrt();
        let hue = if chroma < 0.5 {
            0.0
        } else {
            bb.atan2(a).to_degrees().rem_euclid(360.0)
        };
        Self {
            hue,
            chroma,
            tone: l.clamp(0.0, 100.0),
        }
    }

    /// Convert to the closest in-gamut sRGB color at the target tone.
    pub fn to_rgb(self) -> Rgb {
        let tone = self.tone.clamp(0.0, 100.0);
        if tone <= 0.01 {
            return (0, 0, 0);
        }
        if tone >= 99.99 {
            return (255, 255, 255);
        }
        let rad = self.hue.to_radians();
        let cos_h = rad.cos();
        let sin_h = rad.sin();

        // Binary search chroma downward if the requested chroma is out of sRGB gamut.
        let mut lo = 0.0_f64;
        let mut hi = self.chroma.max(0.0);
        if lab_in_srgb(tone, hi * cos_h, hi * sin_h) {
            return lab_to_rgb_clamped(tone, hi * cos_h, hi * sin_h);
        }
        for _ in 0..16 {
            let mid = (lo + hi) * 0.5;
            if lab_in_srgb(tone, mid * cos_h, mid * sin_h) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lab_to_rgb_clamped(tone, lo * cos_h, lo * sin_h)
    }
}

/// A tonal palette with fixed hue and chroma, evaluated at any M3 tone `0..=100`.
#[derive(Debug, Clone, Copy)]
pub struct TonalPalette {
    pub hue: f64,
    pub chroma: f64,
}

impl TonalPalette {
    pub fn new(hue: f64, chroma: f64) -> Self {
        Self {
            hue: hue.rem_euclid(360.0),
            chroma: chroma.max(0.0),
        }
    }

    pub fn tone(&self, t: f64) -> Rgb {
        Hct {
            hue: self.hue,
            chroma: self.chroma,
            tone: t,
        }
        .to_rgb()
    }
}

// --- CIELAB <-> sRGB (D65) ---

fn rgb_to_lab((r, g, b): Rgb) -> (f64, f64, f64) {
    let lr = srgb_to_linear(r);
    let lg = srgb_to_linear(g);
    let lb = srgb_to_linear(b);

    let x = (0.4124564 * lr + 0.3575761 * lg + 0.1804375 * lb) / 0.95047;
    let y = 0.2126729 * lr + 0.7151522 * lg + 0.0721750 * lb;
    let z = (0.0193339 * lr + 0.1191920 * lg + 0.9503041 * lb) / 1.08883;

    let fx = lab_f(x);
    let fy = lab_f(y);
    let fz = lab_f(z);

    let l = 116.0 * fy - 16.0;
    let a = 500.0 * (fx - fy);
    let bb = 200.0 * (fy - fz);
    (l, a, bb)
}

fn lab_to_linear_srgb(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let fy = (l + 16.0) / 116.0;
    let fx = a / 500.0 + fy;
    let fz = fy - b / 200.0;

    let x = 0.95047 * lab_f_inv(fx);
    let y = lab_f_inv(fy);
    let z = 1.08883 * lab_f_inv(fz);

    let lr = 3.2404542 * x - 1.5371385 * y - 0.4985314 * z;
    let lg = -0.9692660 * x + 1.8760108 * y + 0.0415560 * z;
    let lb = 0.0556434 * x - 0.2040259 * y + 1.0572252 * z;
    (lr, lg, lb)
}

fn lab_in_srgb(l: f64, a: f64, b: f64) -> bool {
    let (lr, lg, lb) = lab_to_linear_srgb(l, a, b);
    let eps = -0.0005;
    let hi = 1.0005;
    (eps..=hi).contains(&lr) && (eps..=hi).contains(&lg) && (eps..=hi).contains(&lb)
}

fn lab_to_rgb_clamped(l: f64, a: f64, b: f64) -> Rgb {
    let (lr, lg, lb) = lab_to_linear_srgb(l, a, b);
    (linear_to_srgb(lr), linear_to_srgb(lg), linear_to_srgb(lb))
}

fn lab_f(t: f64) -> f64 {
    const DELTA: f64 = 6.0 / 29.0;
    if t > DELTA * DELTA * DELTA {
        t.cbrt()
    } else {
        t / (3.0 * DELTA * DELTA) + 4.0 / 29.0
    }
}

fn lab_f_inv(t: f64) -> f64 {
    const DELTA: f64 = 6.0 / 29.0;
    if t > DELTA {
        t * t * t
    } else {
        3.0 * DELTA * DELTA * (t - 4.0 / 29.0)
    }
}

/// Generate a full Material 3 Expressive [`ResolvedTheme`] from a seed hex color.
pub fn generate_hct_theme(
    seed_hex: &str,
    variant: SchemeVariant,
    is_dark: bool,
    contrast: ContrastLevel,
    reduced_motion: bool,
    font_scale: f32,
) -> ResolvedTheme {
    let seed_rgb = parse_hex(seed_hex).unwrap_or((0x22, 0xc5, 0x5e));
    let seed = Hct::from_rgb(seed_rgb);
    let h = seed.hue;
    let c = seed.chroma.max(24.0);

    let (primary_pal, secondary_pal, tertiary_pal, neutral_pal, neutral_var_pal) = match variant {
        SchemeVariant::TonalSpot => (
            TonalPalette::new(h, c.max(36.0)),
            TonalPalette::new(h, 16.0),
            TonalPalette::new(h + 60.0, 24.0),
            TonalPalette::new(h, 4.0),
            TonalPalette::new(h, 8.0),
        ),
        SchemeVariant::Expressive => (
            TonalPalette::new(h + 240.0, 40.0),
            TonalPalette::new(h + 15.0, 24.0),
            TonalPalette::new(h + 120.0, 32.0),
            TonalPalette::new(h + 15.0, 8.0),
            TonalPalette::new(h + 15.0, 12.0),
        ),
        SchemeVariant::Vibrant => (
            TonalPalette::new(h, c.max(48.0)),
            TonalPalette::new(h + 18.0, 24.0),
            TonalPalette::new(h + 36.0, 32.0),
            TonalPalette::new(h, 10.0),
            TonalPalette::new(h, 12.0),
        ),
        SchemeVariant::Fidelity => (
            TonalPalette::new(h, seed.chroma.max(12.0)),
            TonalPalette::new(h, (seed.chroma * 0.5).max(8.0)),
            TonalPalette::new(h + 60.0, (seed.chroma * 0.67).max(12.0)),
            TonalPalette::new(h, (seed.chroma * 0.125).max(2.0)),
            TonalPalette::new(h, (seed.chroma * 0.25).max(4.0)),
        ),
        SchemeVariant::Neutral => (
            TonalPalette::new(h, seed.chroma.min(14.0).max(6.0)),
            TonalPalette::new(h, 8.0),
            TonalPalette::new(h, 14.0),
            TonalPalette::new(h, 2.0),
            TonalPalette::new(h, 3.0),
        ),
    };
    let error_pal = TonalPalette::new(25.0, 64.0);

    // Contrast boost deltas for Medium (0.5) and High (1.0).
    let (
        t_primary,
        t_on_primary,
        t_primary_c,
        t_on_primary_c,
        t_secondary,
        t_on_secondary,
        t_secondary_c,
        t_on_secondary_c,
        t_tertiary,
        t_on_tertiary,
        t_tertiary_c,
        t_on_tertiary_c,
        t_error,
        t_on_error,
        t_error_c,
        t_on_error_c,
        t_surface,
        t_surface_dim,
        t_surface_bright,
        t_sc_lowest,
        t_sc_low,
        t_sc,
        t_sc_high,
        t_sc_highest,
        t_on_surface,
        t_on_surface_var,
        t_outline,
        t_outline_var,
        t_inv_surface,
        t_inv_on_surface,
    ) = if is_dark {
        match contrast {
            ContrastLevel::Standard => (
                80.0, 20.0, 30.0, 90.0, 80.0, 20.0, 30.0, 90.0, 80.0, 20.0, 30.0, 90.0, 80.0,
                20.0, 30.0, 90.0, 6.0, 6.0, 24.0, 4.0, 10.0, 12.0, 17.0, 22.0, 90.0, 80.0, 60.0,
                30.0, 90.0, 20.0,
            ),
            ContrastLevel::Medium => (
                84.0, 14.0, 34.0, 96.0, 84.0, 14.0, 34.0, 96.0, 84.0, 14.0, 34.0, 96.0, 84.0,
                14.0, 34.0, 96.0, 5.0, 5.0, 24.0, 3.0, 9.0, 11.0, 16.0, 21.0, 96.0, 86.0, 72.0,
                42.0, 94.0, 14.0,
            ),
            ContrastLevel::High => (
                90.0, 6.0, 40.0, 100.0, 90.0, 6.0, 40.0, 100.0, 90.0, 6.0, 40.0, 100.0, 90.0, 6.0,
                40.0, 100.0, 3.0, 3.0, 24.0, 1.0, 7.0, 10.0, 15.0, 20.0, 100.0, 92.0, 84.0, 58.0,
                98.0, 6.0,
            ),
        }
    } else {
        match contrast {
            ContrastLevel::Standard => (
                40.0, 100.0, 90.0, 10.0, 40.0, 100.0, 90.0, 10.0, 40.0, 100.0, 90.0, 10.0, 40.0,
                100.0, 90.0, 10.0, 98.0, 87.0, 98.0, 100.0, 96.0, 94.0, 92.0, 90.0, 10.0, 30.0,
                50.0, 80.0, 20.0, 95.0,
            ),
            ContrastLevel::Medium => (
                32.0, 100.0, 86.0, 6.0, 32.0, 100.0, 86.0, 6.0, 32.0, 100.0, 86.0, 6.0, 32.0,
                100.0, 86.0, 6.0, 99.0, 86.0, 99.0, 100.0, 96.0, 94.0, 91.0, 89.0, 6.0, 24.0,
                38.0, 68.0, 14.0, 97.0,
            ),
            ContrastLevel::High => (
                22.0, 100.0, 82.0, 2.0, 22.0, 100.0, 82.0, 2.0, 22.0, 100.0, 82.0, 2.0, 22.0,
                100.0, 82.0, 2.0, 100.0, 84.0, 100.0, 100.0, 96.0, 93.0, 90.0, 87.0, 2.0, 16.0,
                26.0, 52.0, 8.0, 100.0,
            ),
        }
    };

    let surface = neutral_pal.tone(t_surface);
    let surface_container_lowest = neutral_pal.tone(t_sc_lowest);
    let primary = primary_pal.tone(t_primary);
    let on_primary = ensure_contrast(primary_pal.tone(t_on_primary), primary, 4.5);
    let on_surface = ensure_contrast(neutral_pal.tone(t_on_surface), surface, 4.5);
    let on_surface_variant =
        ensure_contrast(neutral_var_pal.tone(t_on_surface_var), surface, 4.5);

    let secondary = secondary_pal.tone(t_secondary);
    let on_secondary = ensure_contrast(secondary_pal.tone(t_on_secondary), secondary, 4.5);
    let tertiary = tertiary_pal.tone(t_tertiary);
    let on_tertiary = ensure_contrast(tertiary_pal.tone(t_on_tertiary), tertiary, 4.5);
    let error = error_pal.tone(t_error);
    let on_error = ensure_contrast(error_pal.tone(t_on_error), error, 4.5);

    let status_online = ensure_contrast(
        TonalPalette::new(142.0, 56.0).tone(if is_dark { 72.0 } else { 38.0 }),
        surface,
        3.0,
    );
    let status_starting = ensure_contrast(
        TonalPalette::new(72.0, 62.0).tone(if is_dark { 76.0 } else { 44.0 }),
        surface,
        3.0,
    );
    let status_crashed = ensure_contrast(
        TonalPalette::new(25.0, 64.0).tone(if is_dark { 70.0 } else { 42.0 }),
        surface,
        3.0,
    );
    let status_offline = neutral_var_pal.tone(if is_dark { 55.0 } else { 52.0 });

    let log_info = ensure_contrast(on_surface, surface_container_lowest, 4.5);
    let log_warn = ensure_contrast(status_starting, surface_container_lowest, 4.5);
    let log_error = ensure_contrast(error, surface_container_lowest, 4.5);
    let log_debug = ensure_contrast(
        TonalPalette::new(225.0, 48.0).tone(if is_dark { 76.0 } else { 40.0 }),
        surface_container_lowest,
        4.5,
    );

    let ratio = contrast_ratio(on_surface, surface);
    let grade = if ratio >= 7.0 {
        format!("AAA {ratio:.1}:1")
    } else if ratio >= 4.5 {
        format!("AA {ratio:.1}:1")
    } else {
        format!("Low {ratio:.1}:1")
    };

    ResolvedTheme {
        is_dark,
        reduced_motion,
        font_scale,
        contrast_ratio_surface: ratio,
        contrast_grade: grade,

        primary,
        on_primary,
        primary_container: primary_pal.tone(t_primary_c),
        on_primary_container: primary_pal.tone(t_on_primary_c),

        secondary,
        on_secondary,
        secondary_container: secondary_pal.tone(t_secondary_c),
        on_secondary_container: secondary_pal.tone(t_on_secondary_c),

        tertiary,
        on_tertiary,
        tertiary_container: tertiary_pal.tone(t_tertiary_c),
        on_tertiary_container: tertiary_pal.tone(t_on_tertiary_c),

        surface,
        surface_dim: neutral_pal.tone(t_surface_dim),
        surface_bright: neutral_pal.tone(t_surface_bright),
        surface_container_lowest,
        surface_container_low: neutral_pal.tone(t_sc_low),
        surface_container: neutral_pal.tone(t_sc),
        surface_container_high: neutral_pal.tone(t_sc_high),
        surface_container_highest: neutral_pal.tone(t_sc_highest),

        on_surface,
        on_surface_variant,
        outline: neutral_var_pal.tone(t_outline),
        outline_variant: neutral_var_pal.tone(t_outline_var),
        inverse_surface: neutral_pal.tone(t_inv_surface),
        inverse_on_surface: neutral_pal.tone(t_inv_on_surface),

        error,
        on_error,
        error_container: error_pal.tone(t_error_c),
        on_error_container: error_pal.tone(t_on_error_c),

        status_online,
        status_starting,
        status_stopping: status_starting,
        status_offline,
        status_crashed,
        status_unresponsive: status_crashed,

        metric_cpu: primary,
        metric_ram: tertiary,
        metric_tps: status_online,

        log_info,
        log_warn,
        log_error,
        log_debug,
        selection_bg: blend(surface_container_lowest, primary, if is_dark { 0.24 } else { 0.18 }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hct_round_trip_preserves_tone() {
        let rgb = (0x22, 0xc5, 0x5e);
        let hct = Hct::from_rgb(rgb);
        let back = hct.to_rgb();
        let hct2 = Hct::from_rgb(back);
        assert!((hct.tone - hct2.tone).abs() < 2.0);
    }

    #[test]
    fn all_hct_variants_pass_wcag_aa() {
        let variants = [
            SchemeVariant::TonalSpot,
            SchemeVariant::Expressive,
            SchemeVariant::Vibrant,
            SchemeVariant::Fidelity,
            SchemeVariant::Neutral,
        ];
        let contrasts = [
            ContrastLevel::Standard,
            ContrastLevel::Medium,
            ContrastLevel::High,
        ];
        for variant in variants {
            for is_dark in [true, false] {
                for contrast in contrasts {
                    let theme =
                        generate_hct_theme("#10B981", variant, is_dark, contrast, false, 1.0);
                    assert!(
                        contrast_ratio(theme.on_surface, theme.surface) >= 4.5,
                        "on_surface/surface failed for {variant:?} dark={is_dark} {contrast:?}"
                    );
                    assert!(
                        contrast_ratio(theme.on_primary, theme.primary) >= 4.5,
                        "on_primary/primary failed for {variant:?} dark={is_dark} {contrast:?}"
                    );
                }
            }
        }
    }
}

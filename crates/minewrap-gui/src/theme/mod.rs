//! Multi-theme engine: persisted `theme.json`, HCT dynamic seed generator,
//! curated open-source presets, and WCAG AA contrast validation.

pub mod contrast;
pub mod hct;
pub mod presets;

use std::path::{Path, PathBuf};

use contrast::Rgb;
use serde::{Deserialize, Serialize};

/// Which theme engine produces the active palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeEngine {
    Preset,
    Hct,
}

impl Default for ThemeEngine {
    fn default() -> Self {
        Self::Preset
    }
}

/// Material 3 scheme variants for the HCT seed generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SchemeVariant {
    TonalSpot,
    Expressive,
    Vibrant,
    Fidelity,
    Neutral,
}

impl Default for SchemeVariant {
    fn default() -> Self {
        Self::Expressive
    }
}

impl SchemeVariant {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TonalSpot => "tonal-spot",
            Self::Expressive => "expressive",
            Self::Vibrant => "vibrant",
            Self::Fidelity => "fidelity",
            Self::Neutral => "neutral",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "tonal-spot" => Self::TonalSpot,
            "vibrant" => Self::Vibrant,
            "fidelity" => Self::Fidelity,
            "neutral" => Self::Neutral,
            _ => Self::Expressive,
        }
    }
}

/// Light / Dark / System mode preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeMode {
    Dark,
    Light,
    System,
}

impl Default for ThemeMode {
    fn default() -> Self {
        Self::Dark
    }
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::System => "system",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "light" => Self::Light,
            "system" => Self::System,
            _ => Self::Dark,
        }
    }
}

/// M3 contrast level for HCT generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContrastLevel {
    Standard,
    Medium,
    High,
}

impl Default for ContrastLevel {
    fn default() -> Self {
        Self::Standard
    }
}

impl ContrastLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "medium" => Self::Medium,
            "high" => Self::High,
            _ => Self::Standard,
        }
    }
}

/// Persisted user theme configuration (`XDG_CONFIG_HOME/minewrap/theme.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub engine: ThemeEngine,
    pub preset_id: String,
    pub accent_id: String,
    pub seed_hex: String,
    pub scheme_variant: SchemeVariant,
    pub mode: ThemeMode,
    pub contrast: ContrastLevel,
    pub reduced_motion: bool,
    pub font_scale: f32,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            engine: ThemeEngine::Preset,
            preset_id: "catppuccin-mocha".to_string(),
            accent_id: "mauve".to_string(),
            seed_hex: "#22c55e".to_string(),
            scheme_variant: SchemeVariant::Expressive,
            mode: ThemeMode::Dark,
            contrast: ContrastLevel::Standard,
            reduced_motion: false,
            font_scale: 1.0,
        }
    }
}

/// Complete resolved Material 3 Expressive token set pushed to Slint's `Theme` global.
#[derive(Debug, Clone)]
pub struct ResolvedTheme {
    pub is_dark: bool,
    pub reduced_motion: bool,
    pub font_scale: f32,
    pub contrast_ratio_surface: f32,
    pub contrast_grade: String,

    pub primary: Rgb,
    pub on_primary: Rgb,
    pub primary_container: Rgb,
    pub on_primary_container: Rgb,

    pub secondary: Rgb,
    pub on_secondary: Rgb,
    pub secondary_container: Rgb,
    pub on_secondary_container: Rgb,

    pub tertiary: Rgb,
    pub on_tertiary: Rgb,
    pub tertiary_container: Rgb,
    pub on_tertiary_container: Rgb,

    pub surface: Rgb,
    pub surface_dim: Rgb,
    pub surface_bright: Rgb,
    pub surface_container_lowest: Rgb,
    pub surface_container_low: Rgb,
    pub surface_container: Rgb,
    pub surface_container_high: Rgb,
    pub surface_container_highest: Rgb,

    pub on_surface: Rgb,
    pub on_surface_variant: Rgb,
    pub outline: Rgb,
    pub outline_variant: Rgb,
    pub inverse_surface: Rgb,
    pub inverse_on_surface: Rgb,

    pub error: Rgb,
    pub on_error: Rgb,
    pub error_container: Rgb,
    pub on_error_container: Rgb,

    pub status_online: Rgb,
    pub status_starting: Rgb,
    pub status_stopping: Rgb,
    pub status_offline: Rgb,
    pub status_crashed: Rgb,
    pub status_unresponsive: Rgb,

    pub metric_cpu: Rgb,
    pub metric_ram: Rgb,
    pub metric_tps: Rgb,

    pub log_info: Rgb,
    pub log_warn: Rgb,
    pub log_error: Rgb,
    pub log_debug: Rgb,
    pub selection_bg: Rgb,
}

/// Resolve `XDG_CONFIG_HOME/minewrap/theme.json` (fallback `~/.config/minewrap/theme.json`).
pub fn theme_json_path() -> PathBuf {
    let dir = if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        PathBuf::from(x).join("minewrap")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".config").join("minewrap")
    } else {
        PathBuf::from(".")
    };
    dir.join("theme.json")
}

impl ThemeConfig {
    /// Load from the default XDG config path, falling back to [`Default`].
    pub fn load() -> Self {
        Self::load_at(&theme_json_path())
    }

    /// Load from an explicit path (test seam).
    pub fn load_at(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Save atomically to the default XDG config path.
    pub fn save(&self) -> std::io::Result<()> {
        self.save_at(&theme_json_path())
    }

    /// Save atomically to an explicit path (test seam).
    pub fn save_at(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Best-effort detection of system dark/light preference without external deps.
pub fn detect_system_dark() -> bool {
    if let Ok(gtk) = std::env::var("GTK_THEME") {
        let lower = gtk.to_ascii_lowercase();
        if lower.contains("light") {
            return false;
        }
        if lower.contains("dark") {
            return true;
        }
    }
    if let Ok(cfg) = std::env::var("COLORFGBG") {
        if let Some((_, bg)) = cfg.rsplit_once(';') {
            if let Ok(n) = bg.trim().parse::<u8>() {
                return n < 8;
            }
        }
    }
    true
}

/// Resolve a [`ThemeConfig`] into a complete [`ResolvedTheme`].
pub fn resolve_theme(config: &ThemeConfig) -> ResolvedTheme {
    let scale = config.font_scale.clamp(0.85, 1.25);
    match config.engine {
        ThemeEngine::Preset => {
            presets::resolve_preset(&config.preset_id, &config.accent_id, config.reduced_motion, scale)
        }
        ThemeEngine::Hct => {
            let is_dark = match config.mode {
                ThemeMode::Dark => true,
                ThemeMode::Light => false,
                ThemeMode::System => detect_system_dark(),
            };
            hct::generate_hct_theme(
                &config.seed_hex,
                config.scheme_variant,
                is_dark,
                config.contrast,
                config.reduced_motion,
                scale,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_config_round_trip_at_scratch_path() {
        let dir = std::env::temp_dir().join(format!(
            "minewrap-theme-test-{}",
            std::process::id()
        ));
        let path = dir.join("theme.json");
        let cfg = ThemeConfig {
            engine: ThemeEngine::Hct,
            preset_id: "nord-dark".to_string(),
            accent_id: "teal".to_string(),
            seed_hex: "#8b5cf6".to_string(),
            scheme_variant: SchemeVariant::Vibrant,
            mode: ThemeMode::Light,
            contrast: ContrastLevel::High,
            reduced_motion: true,
            font_scale: 1.1,
        };
        cfg.save_at(&path).expect("save theme.json");
        let loaded = ThemeConfig::load_at(&path);
        assert_eq!(cfg, loaded);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_theme_handles_both_engines() {
        let preset_cfg = ThemeConfig::default();
        let preset_resolved = resolve_theme(&preset_cfg);
        assert!(preset_resolved.contrast_ratio_surface >= 4.5);

        let hct_cfg = ThemeConfig {
            engine: ThemeEngine::Hct,
            seed_hex: "#e11d48".to_string(),
            ..ThemeConfig::default()
        };
        let hct_resolved = resolve_theme(&hct_cfg);
        assert!(hct_resolved.contrast_ratio_surface >= 4.5);
    }
}

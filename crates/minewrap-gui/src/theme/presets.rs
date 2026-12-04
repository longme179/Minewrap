//! Curated open-source color palettes mapped to Material 3 Expressive roles.

use crate::theme::ResolvedTheme;
use crate::theme::contrast::{Rgb, best_on_color, blend, contrast_ratio, ensure_contrast, parse_hex};

/// Metadata describing a built-in curated preset for the Theme Studio gallery.
#[derive(Debug, Clone)]
pub struct PresetMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub family: &'static str,
    pub is_dark: bool,
    pub supports_accents: bool,
    pub preview_surface: &'static str,
    pub preview_primary: &'static str,
    pub preview_secondary: &'static str,
    pub preview_tertiary: &'static str,
}

/// Catppuccin 14-accent descriptor.
#[derive(Debug, Clone, Copy)]
pub struct CatppuccinAccent {
    pub id: &'static str,
    pub name: &'static str,
    pub latte: &'static str,
    pub frappe: &'static str,
    pub macchiato: &'static str,
    pub mocha: &'static str,
}

pub const CATPPUCCIN_ACCENTS: &[CatppuccinAccent] = &[
    CatppuccinAccent { id: "rosewater", name: "Rosewater", latte: "#dc8a78", frappe: "#f2d5cf", macchiato: "#f4dbd6", mocha: "#f5e0dc" },
    CatppuccinAccent { id: "flamingo", name: "Flamingo", latte: "#dd7878", frappe: "#eebebe", macchiato: "#f0c6c6", mocha: "#f2cdcd" },
    CatppuccinAccent { id: "pink", name: "Pink", latte: "#ea76cb", frappe: "#f4b8e4", macchiato: "#f5bde6", mocha: "#f5c2e7" },
    CatppuccinAccent { id: "mauve", name: "Mauve", latte: "#8839ef", frappe: "#ca9ee6", macchiato: "#c6a0f6", mocha: "#cba6f7" },
    CatppuccinAccent { id: "red", name: "Red", latte: "#d20f39", frappe: "#e78284", macchiato: "#ed8796", mocha: "#f38ba8" },
    CatppuccinAccent { id: "maroon", name: "Maroon", latte: "#e64553", frappe: "#ea999c", macchiato: "#ee99a0", mocha: "#eba0ac" },
    CatppuccinAccent { id: "peach", name: "Peach", latte: "#fe640b", frappe: "#ef9f76", macchiato: "#f5a97f", mocha: "#fab387" },
    CatppuccinAccent { id: "yellow", name: "Yellow", latte: "#df8e1d", frappe: "#e5c890", macchiato: "#eed49f", mocha: "#f9e2af" },
    CatppuccinAccent { id: "green", name: "Green", latte: "#40a02b", frappe: "#a6d189", macchiato: "#a6da95", mocha: "#a6e3a1" },
    CatppuccinAccent { id: "teal", name: "Teal", latte: "#179299", frappe: "#81c8be", macchiato: "#8bd5ca", mocha: "#94e2d5" },
    CatppuccinAccent { id: "sky", name: "Sky", latte: "#04a5e5", frappe: "#99d1db", macchiato: "#91d7e3", mocha: "#89dceb" },
    CatppuccinAccent { id: "sapphire", name: "Sapphire", latte: "#209fb5", frappe: "#85c1dc", macchiato: "#7dc4e4", mocha: "#74c7ec" },
    CatppuccinAccent { id: "blue", name: "Blue", latte: "#1e66f5", frappe: "#8caaee", macchiato: "#8aadf4", mocha: "#89b4fa" },
    CatppuccinAccent { id: "lavender", name: "Lavender", latte: "#7287fd", frappe: "#babbf1", macchiato: "#b7bdf8", mocha: "#b4befe" },
];

pub const PRESETS: &[PresetMeta] = &[
    PresetMeta { id: "catppuccin-mocha", name: "Catppuccin Mocha", family: "Catppuccin", is_dark: true, supports_accents: true, preview_surface: "#1e1e2e", preview_primary: "#cba6f7", preview_secondary: "#89b4fa", preview_tertiary: "#94e2d5" },
    PresetMeta { id: "catppuccin-macchiato", name: "Catppuccin Macchiato", family: "Catppuccin", is_dark: true, supports_accents: true, preview_surface: "#24273a", preview_primary: "#c6a0f6", preview_secondary: "#8aadf4", preview_tertiary: "#8bd5ca" },
    PresetMeta { id: "catppuccin-frappe", name: "Catppuccin Frappé", family: "Catppuccin", is_dark: true, supports_accents: true, preview_surface: "#303446", preview_primary: "#ca9ee6", preview_secondary: "#8caaee", preview_tertiary: "#81c8be" },
    PresetMeta { id: "catppuccin-latte", name: "Catppuccin Latte", family: "Catppuccin", is_dark: false, supports_accents: true, preview_surface: "#eff1f5", preview_primary: "#8839ef", preview_secondary: "#1e66f5", preview_tertiary: "#179299" },
    PresetMeta { id: "rose-pine", name: "Rosé Pine", family: "Rosé Pine", is_dark: true, supports_accents: false, preview_surface: "#191724", preview_primary: "#c4a7e7", preview_secondary: "#31748f", preview_tertiary: "#9ccfd8" },
    PresetMeta { id: "rose-pine-moon", name: "Rosé Pine Moon", family: "Rosé Pine", is_dark: true, supports_accents: false, preview_surface: "#232136", preview_primary: "#c4a7e7", preview_secondary: "#3e8fb0", preview_tertiary: "#9ccfd8" },
    PresetMeta { id: "rose-pine-dawn", name: "Rosé Pine Dawn", family: "Rosé Pine", is_dark: false, supports_accents: false, preview_surface: "#faf4ed", preview_primary: "#907aa9", preview_secondary: "#286983", preview_tertiary: "#56949f" },
    PresetMeta { id: "tokyo-night", name: "Tokyo Night", family: "Tokyo Night", is_dark: true, supports_accents: false, preview_surface: "#1a1b26", preview_primary: "#7aa2f7", preview_secondary: "#bb9af7", preview_tertiary: "#73daca" },
    PresetMeta { id: "tokyo-night-storm", name: "Tokyo Night Storm", family: "Tokyo Night", is_dark: true, supports_accents: false, preview_surface: "#24283b", preview_primary: "#7aa2f7", preview_secondary: "#bb9af7", preview_tertiary: "#73daca" },
    PresetMeta { id: "tokyo-night-day", name: "Tokyo Night Day", family: "Tokyo Night", is_dark: false, supports_accents: false, preview_surface: "#e1e2e7", preview_primary: "#2e7de9", preview_secondary: "#9854f1", preview_tertiary: "#118c74" },
    PresetMeta { id: "gruvbox-dark", name: "Gruvbox Dark", family: "Gruvbox", is_dark: true, supports_accents: false, preview_surface: "#282828", preview_primary: "#8ec07c", preview_secondary: "#83a598", preview_tertiary: "#fabd2f" },
    PresetMeta { id: "gruvbox-light", name: "Gruvbox Light", family: "Gruvbox", is_dark: false, supports_accents: false, preview_surface: "#fbf1c7", preview_primary: "#427b58", preview_secondary: "#076678", preview_tertiary: "#b57614" },
    PresetMeta { id: "nord-dark", name: "Nord Polar Night", family: "Nord", is_dark: true, supports_accents: false, preview_surface: "#2e3440", preview_primary: "#88c0d0", preview_secondary: "#81a1c1", preview_tertiary: "#a3be8c" },
    PresetMeta { id: "nord-light", name: "Nord Snow Storm", family: "Nord", is_dark: false, supports_accents: false, preview_surface: "#eceff4", preview_primary: "#5e81ac", preview_secondary: "#4c566a", preview_tertiary: "#3b6e6c" },
    PresetMeta { id: "everforest-dark", name: "Everforest Dark", family: "Everforest", is_dark: true, supports_accents: false, preview_surface: "#2d353b", preview_primary: "#a7c080", preview_secondary: "#83c092", preview_tertiary: "#dbbc7f" },
    PresetMeta { id: "everforest-light", name: "Everforest Light", family: "Everforest", is_dark: false, supports_accents: false, preview_surface: "#fdf6e3", preview_primary: "#6f8c37", preview_secondary: "#35a77c", preview_tertiary: "#dfa000" },
    PresetMeta { id: "dracula", name: "Dracula", family: "Dracula", is_dark: true, supports_accents: false, preview_surface: "#282a36", preview_primary: "#bd93f9", preview_secondary: "#8be9fd", preview_tertiary: "#50fa7b" },
    PresetMeta { id: "kanagawa-wave", name: "Kanagawa Wave", family: "Kanagawa", is_dark: true, supports_accents: false, preview_surface: "#1f1f28", preview_primary: "#7e9cd8", preview_secondary: "#957fb8", preview_tertiary: "#7aa89f" },
    PresetMeta { id: "flexoki-dark", name: "Flexoki Dark", family: "Flexoki", is_dark: true, supports_accents: false, preview_surface: "#100f0f", preview_primary: "#4385be", preview_secondary: "#8b7ec8", preview_tertiary: "#3aa99f" },
    PresetMeta { id: "flexoki-light", name: "Flexoki Light", family: "Flexoki", is_dark: false, supports_accents: false, preview_surface: "#fffcf0", preview_primary: "#205ea6", preview_secondary: "#5e409d", preview_tertiary: "#24837b" },
];

struct PaletteSpec {
    is_dark: bool,
    surface: &'static str,
    surface_dim: &'static str,
    surface_bright: &'static str,
    surface_container_lowest: &'static str,
    surface_container_low: &'static str,
    surface_container: &'static str,
    surface_container_high: &'static str,
    surface_container_highest: &'static str,
    on_surface: &'static str,
    on_surface_variant: &'static str,
    outline: &'static str,
    outline_variant: &'static str,
    primary: &'static str,
    secondary: &'static str,
    tertiary: &'static str,
    error: &'static str,
    green: &'static str,
    yellow: &'static str,
    blue: &'static str,
}

fn hex(s: &str) -> Rgb {
    parse_hex(s).expect("built-in preset hex must be valid")
}

fn build_from_spec(spec: PaletteSpec, reduced_motion: bool, font_scale: f32) -> ResolvedTheme {
    let surface = hex(spec.surface);
    let surface_container_lowest = hex(spec.surface_container_lowest);
    let on_surface = ensure_contrast(hex(spec.on_surface), surface, 4.5);
    let on_surface_variant = ensure_contrast(hex(spec.on_surface_variant), surface, 4.5);

    let primary = hex(spec.primary);
    let on_primary = ensure_contrast(
        best_on_color(primary, hex(spec.surface_container_lowest), on_surface),
        primary,
        4.5,
    );
    let secondary = hex(spec.secondary);
    let on_secondary = ensure_contrast(
        best_on_color(secondary, hex(spec.surface_container_lowest), on_surface),
        secondary,
        4.5,
    );
    let tertiary = hex(spec.tertiary);
    let on_tertiary = ensure_contrast(
        best_on_color(tertiary, hex(spec.surface_container_lowest), on_surface),
        tertiary,
        4.5,
    );
    let error = hex(spec.error);
    let on_error = ensure_contrast(
        best_on_color(error, hex(spec.surface_container_lowest), on_surface),
        error,
        4.5,
    );

    let container_mix = if spec.is_dark { 0.24 } else { 0.18 };
    let primary_container = blend(surface, primary, container_mix);
    let on_primary_container = ensure_contrast(on_surface, primary_container, 4.5);
    let secondary_container = blend(surface, secondary, container_mix);
    let on_secondary_container = ensure_contrast(on_surface, secondary_container, 4.5);
    let tertiary_container = blend(surface, tertiary, container_mix);
    let on_tertiary_container = ensure_contrast(on_surface, tertiary_container, 4.5);
    let error_container = blend(surface, error, container_mix);
    let on_error_container = ensure_contrast(on_surface, error_container, 4.5);

    let status_online = ensure_contrast(hex(spec.green), surface, 3.0);
    let status_starting = ensure_contrast(hex(spec.yellow), surface, 3.0);
    let status_crashed = ensure_contrast(error, surface, 3.0);
    let status_offline = hex(spec.outline);

    let log_info = ensure_contrast(on_surface, surface_container_lowest, 4.5);
    let log_warn = ensure_contrast(hex(spec.yellow), surface_container_lowest, 4.5);
    let log_error = ensure_contrast(error, surface_container_lowest, 4.5);
    let log_debug = ensure_contrast(hex(spec.blue), surface_container_lowest, 4.5);

    let ratio = contrast_ratio(on_surface, surface);
    let contrast_grade = if ratio >= 7.0 {
        format!("AAA {ratio:.1}:1")
    } else if ratio >= 4.5 {
        format!("AA {ratio:.1}:1")
    } else {
        format!("Low {ratio:.1}:1")
    };

    ResolvedTheme {
        is_dark: spec.is_dark,
        reduced_motion,
        font_scale,
        contrast_ratio_surface: ratio,
        contrast_grade,

        primary,
        on_primary,
        primary_container,
        on_primary_container,

        secondary,
        on_secondary,
        secondary_container,
        on_secondary_container,

        tertiary,
        on_tertiary,
        tertiary_container,
        on_tertiary_container,

        surface,
        surface_dim: hex(spec.surface_dim),
        surface_bright: hex(spec.surface_bright),
        surface_container_lowest,
        surface_container_low: hex(spec.surface_container_low),
        surface_container: hex(spec.surface_container),
        surface_container_high: hex(spec.surface_container_high),
        surface_container_highest: hex(spec.surface_container_highest),

        on_surface,
        on_surface_variant,
        outline: hex(spec.outline),
        outline_variant: hex(spec.outline_variant),
        inverse_surface: on_surface,
        inverse_on_surface: surface,

        error,
        on_error,
        error_container,
        on_error_container,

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
        selection_bg: blend(
            surface_container_lowest,
            primary,
            if spec.is_dark { 0.25 } else { 0.18 },
        ),
    }
}

fn catppuccin_accent_hex(flavor: &str, accent_id: &str) -> &'static str {
    let acc = CATPPUCCIN_ACCENTS
        .iter()
        .find(|a| a.id == accent_id)
        .unwrap_or(&CATPPUCCIN_ACCENTS[3]); // mauve
    match flavor {
        "catppuccin-latte" => acc.latte,
        "catppuccin-frappe" => acc.frappe,
        "catppuccin-macchiato" => acc.macchiato,
        _ => acc.mocha,
    }
}

/// Resolve a curated open-source preset by `preset_id` (and optional `accent_id`
/// for Catppuccin flavors). Falls back to `catppuccin-mocha` on unknown IDs.
pub fn resolve_preset(
    preset_id: &str,
    accent_id: &str,
    reduced_motion: bool,
    font_scale: f32,
) -> ResolvedTheme {
    let spec = match preset_id {
        "catppuccin-latte" => PaletteSpec {
            is_dark: false,
            surface: "#eff1f5",
            surface_dim: "#e6e9ef",
            surface_bright: "#ffffff",
            surface_container_lowest: "#ffffff",
            surface_container_low: "#e6e9ef",
            surface_container: "#dce0e8",
            surface_container_high: "#ccd0da",
            surface_container_highest: "#bcc0cc",
            on_surface: "#4c4f69",
            on_surface_variant: "#5c5f77",
            outline: "#7c7f93",
            outline_variant: "#bcc0cc",
            primary: catppuccin_accent_hex("catppuccin-latte", accent_id),
            secondary: "#1e66f5",
            tertiary: "#179299",
            error: "#d20f39",
            green: "#40a02b",
            yellow: "#df8e1d",
            blue: "#04a5e5",
        },
        "catppuccin-frappe" => PaletteSpec {
            is_dark: true,
            surface: "#303446",
            surface_dim: "#292c3c",
            surface_bright: "#51576d",
            surface_container_lowest: "#232634",
            surface_container_low: "#292c3c",
            surface_container: "#414559",
            surface_container_high: "#51576d",
            surface_container_highest: "#626880",
            on_surface: "#c6d0f5",
            on_surface_variant: "#b5bfe2",
            outline: "#737994",
            outline_variant: "#51576d",
            primary: catppuccin_accent_hex("catppuccin-frappe", accent_id),
            secondary: "#8caaee",
            tertiary: "#81c8be",
            error: "#e78284",
            green: "#a6d189",
            yellow: "#e5c890",
            blue: "#99d1db",
        },
        "catppuccin-macchiato" => PaletteSpec {
            is_dark: true,
            surface: "#24273a",
            surface_dim: "#1e2030",
            surface_bright: "#494d64",
            surface_container_lowest: "#181926",
            surface_container_low: "#1e2030",
            surface_container: "#363a4f",
            surface_container_high: "#494d64",
            surface_container_highest: "#5b6078",
            on_surface: "#cad3f5",
            on_surface_variant: "#b8c0e0",
            outline: "#6e738d",
            outline_variant: "#494d64",
            primary: catppuccin_accent_hex("catppuccin-macchiato", accent_id),
            secondary: "#8aadf4",
            tertiary: "#8bd5ca",
            error: "#ed8796",
            green: "#a6da95",
            yellow: "#eed49f",
            blue: "#91d7e3",
        },
        "rose-pine" => PaletteSpec {
            is_dark: true,
            surface: "#191724",
            surface_dim: "#14121d",
            surface_bright: "#403d52",
            surface_container_lowest: "#12101a",
            surface_container_low: "#1f1d2e",
            surface_container: "#26233a",
            surface_container_high: "#322e47",
            surface_container_highest: "#403d52",
            on_surface: "#e0def4",
            on_surface_variant: "#908caa",
            outline: "#6e6a86",
            outline_variant: "#403d52",
            primary: "#c4a7e7",
            secondary: "#31748f",
            tertiary: "#9ccfd8",
            error: "#eb6f92",
            green: "#9ccfd8",
            yellow: "#f6c177",
            blue: "#31748f",
        },
        "rose-pine-moon" => PaletteSpec {
            is_dark: true,
            surface: "#232136",
            surface_dim: "#1c1a2c",
            surface_bright: "#44415a",
            surface_container_lowest: "#191727",
            surface_container_low: "#2a273f",
            surface_container: "#393552",
            surface_container_high: "#44415a",
            surface_container_highest: "#56526e",
            on_surface: "#e0def4",
            on_surface_variant: "#908caa",
            outline: "#6e6a86",
            outline_variant: "#44415a",
            primary: "#c4a7e7",
            secondary: "#3e8fb0",
            tertiary: "#9ccfd8",
            error: "#eb6f92",
            green: "#9ccfd8",
            yellow: "#f6c177",
            blue: "#3e8fb0",
        },
        "rose-pine-dawn" => PaletteSpec {
            is_dark: false,
            surface: "#faf4ed",
            surface_dim: "#f2e9e1",
            surface_bright: "#fffaf3",
            surface_container_lowest: "#fffaf3",
            surface_container_low: "#f2e9e1",
            surface_container: "#e8ded5",
            surface_container_high: "#dfdad9",
            surface_container_highest: "#cecacd",
            on_surface: "#575279",
            on_surface_variant: "#797593",
            outline: "#9893a5",
            outline_variant: "#dfdad9",
            primary: "#907aa9",
            secondary: "#286983",
            tertiary: "#56949f",
            error: "#b4637a",
            green: "#286983",
            yellow: "#ea9d34",
            blue: "#56949f",
        },
        "tokyo-night" => PaletteSpec {
            is_dark: true,
            surface: "#1a1b26",
            surface_dim: "#16161e",
            surface_bright: "#3b4261",
            surface_container_lowest: "#13131a",
            surface_container_low: "#16161e",
            surface_container: "#24283b",
            surface_container_high: "#292e42",
            surface_container_highest: "#3b4261",
            on_surface: "#c0caf5",
            on_surface_variant: "#a9b1d6",
            outline: "#565f89",
            outline_variant: "#3b4261",
            primary: "#7aa2f7",
            secondary: "#bb9af7",
            tertiary: "#73daca",
            error: "#f7768e",
            green: "#9ece6a",
            yellow: "#e0af68",
            blue: "#7dcfff",
        },
        "tokyo-night-storm" => PaletteSpec {
            is_dark: true,
            surface: "#24283b",
            surface_dim: "#1f2335",
            surface_bright: "#414868",
            surface_container_lowest: "#1a1e2e",
            surface_container_low: "#1f2335",
            surface_container: "#292e42",
            surface_container_high: "#333952",
            surface_container_highest: "#414868",
            on_surface: "#c0caf5",
            on_surface_variant: "#a9b1d6",
            outline: "#565f89",
            outline_variant: "#414868",
            primary: "#7aa2f7",
            secondary: "#bb9af7",
            tertiary: "#73daca",
            error: "#f7768e",
            green: "#9ece6a",
            yellow: "#e0af68",
            blue: "#7dcfff",
        },
        "tokyo-night-day" => PaletteSpec {
            is_dark: false,
            surface: "#e1e2e7",
            surface_dim: "#d5d6db",
            surface_bright: "#f5f5f7",
            surface_container_lowest: "#f5f5f7",
            surface_container_low: "#d5d6db",
            surface_container: "#c9cbd3",
            surface_container_high: "#c0c3ce",
            surface_container_highest: "#b4b8c6",
            on_surface: "#3760bf",
            on_surface_variant: "#6172b0",
            outline: "#8990b3",
            outline_variant: "#c0c3ce",
            primary: "#2e7de9",
            secondary: "#7847bd",
            tertiary: "#118c74",
            error: "#c64343",
            green: "#485e30",
            yellow: "#8c6c3e",
            blue: "#007197",
        },
        "gruvbox-dark" => PaletteSpec {
            is_dark: true,
            surface: "#282828",
            surface_dim: "#1d2021",
            surface_bright: "#504945",
            surface_container_lowest: "#1d2021",
            surface_container_low: "#32302f",
            surface_container: "#3c3836",
            surface_container_high: "#504945",
            surface_container_highest: "#665c54",
            on_surface: "#ebdbb2",
            on_surface_variant: "#d5c4a1",
            outline: "#928374",
            outline_variant: "#504945",
            primary: "#8ec07c",
            secondary: "#83a598",
            tertiary: "#fabd2f",
            error: "#fb4934",
            green: "#b8bb26",
            yellow: "#fabd2f",
            blue: "#83a598",
        },
        "gruvbox-light" => PaletteSpec {
            is_dark: false,
            surface: "#fbf1c7",
            surface_dim: "#f2e5bc",
            surface_bright: "#f9f5d7",
            surface_container_lowest: "#f9f5d7",
            surface_container_low: "#f2e5bc",
            surface_container: "#ebdbb2",
            surface_container_high: "#d5c4a1",
            surface_container_highest: "#bdae93",
            on_surface: "#3c3836",
            on_surface_variant: "#504945",
            outline: "#7c6f64",
            outline_variant: "#d5c4a1",
            primary: "#427b58",
            secondary: "#076678",
            tertiary: "#b57614",
            error: "#9d0006",
            green: "#79740e",
            yellow: "#b57614",
            blue: "#076678",
        },
        "nord-dark" => PaletteSpec {
            is_dark: true,
            surface: "#2e3440",
            surface_dim: "#242933",
            surface_bright: "#4c566a",
            surface_container_lowest: "#212630",
            surface_container_low: "#292e39",
            surface_container: "#3b4252",
            surface_container_high: "#434c5e",
            surface_container_highest: "#4c566a",
            on_surface: "#eceff4",
            on_surface_variant: "#d8dee9",
            outline: "#616e88",
            outline_variant: "#434c5e",
            primary: "#88c0d0",
            secondary: "#81a1c1",
            tertiary: "#a3be8c",
            error: "#bf616a",
            green: "#a3be8c",
            yellow: "#ebcb8b",
            blue: "#88c0d0",
        },
        "nord-light" => PaletteSpec {
            is_dark: false,
            surface: "#eceff4",
            surface_dim: "#e5e9f0",
            surface_bright: "#ffffff",
            surface_container_lowest: "#ffffff",
            surface_container_low: "#e5e9f0",
            surface_container: "#d8dee9",
            surface_container_high: "#cbd3e1",
            surface_container_highest: "#bcc6d7",
            on_surface: "#2e3440",
            on_surface_variant: "#434c5e",
            outline: "#616e88",
            outline_variant: "#cbd3e1",
            primary: "#5e81ac",
            secondary: "#4c566a",
            tertiary: "#3b6e6c",
            error: "#bf616a",
            green: "#4f7a44",
            yellow: "#9e7429",
            blue: "#5e81ac",
        },
        "everforest-dark" => PaletteSpec {
            is_dark: true,
            surface: "#2d353b",
            surface_dim: "#232a2e",
            surface_bright: "#4f585e",
            surface_container_lowest: "#1e2326",
            surface_container_low: "#272e33",
            surface_container: "#343f44",
            surface_container_high: "#3d484d",
            surface_container_highest: "#475258",
            on_surface: "#d3c6aa",
            on_surface_variant: "#9da9a0",
            outline: "#7a8478",
            outline_variant: "#475258",
            primary: "#a7c080",
            secondary: "#83c092",
            tertiary: "#dbbc7f",
            error: "#e67e80",
            green: "#a7c080",
            yellow: "#dbbc7f",
            blue: "#7fbbb3",
        },
        "everforest-light" => PaletteSpec {
            is_dark: false,
            surface: "#fdf6e3",
            surface_dim: "#efebd4",
            surface_bright: "#fffbef",
            surface_container_lowest: "#fffbef",
            surface_container_low: "#f4f0d9",
            surface_container: "#efebd4",
            surface_container_high: "#e6e2cc",
            surface_container_highest: "#ddd8be",
            on_surface: "#5c6a72",
            on_surface_variant: "#708089",
            outline: "#939f91",
            outline_variant: "#e6e2cc",
            primary: "#6f8c37",
            secondary: "#35a77c",
            tertiary: "#dfa000",
            error: "#f85552",
            green: "#6f8c37",
            yellow: "#dfa000",
            blue: "#3a94c5",
        },
        "dracula" => PaletteSpec {
            is_dark: true,
            surface: "#282a36",
            surface_dim: "#21222c",
            surface_bright: "#44475a",
            surface_container_lowest: "#191a21",
            surface_container_low: "#21222c",
            surface_container: "#343746",
            surface_container_high: "#44475a",
            surface_container_highest: "#54586e",
            on_surface: "#f8f8f2",
            on_surface_variant: "#bfbfbf",
            outline: "#6272a4",
            outline_variant: "#44475a",
            primary: "#bd93f9",
            secondary: "#8be9fd",
            tertiary: "#50fa7b",
            error: "#ff5555",
            green: "#50fa7b",
            yellow: "#f1fa8c",
            blue: "#8be9fd",
        },
        "kanagawa-wave" => PaletteSpec {
            is_dark: true,
            surface: "#1f1f28",
            surface_dim: "#16161d",
            surface_bright: "#363646",
            surface_container_lowest: "#16161d",
            surface_container_low: "#1a1a22",
            surface_container: "#2a2a37",
            surface_container_high: "#363646",
            surface_container_highest: "#54546d",
            on_surface: "#dcd7ba",
            on_surface_variant: "#c8c093",
            outline: "#727169",
            outline_variant: "#363646",
            primary: "#7e9cd8",
            secondary: "#957fb8",
            tertiary: "#7aa89f",
            error: "#e82424",
            green: "#98bb6c",
            yellow: "#e6c384",
            blue: "#7fb4ca",
        },
        "flexoki-dark" => PaletteSpec {
            is_dark: true,
            surface: "#100f0f",
            surface_dim: "#0a0909",
            surface_bright: "#282726",
            surface_container_lowest: "#080707",
            surface_container_low: "#1c1b1a",
            surface_container: "#282726",
            surface_container_high: "#343331",
            surface_container_highest: "#403e3c",
            on_surface: "#cecdc3",
            on_surface_variant: "#878580",
            outline: "#575653",
            outline_variant: "#343331",
            primary: "#4385be",
            secondary: "#8b7ec8",
            tertiary: "#3aa99f",
            error: "#d14d41",
            green: "#879a39",
            yellow: "#d0a215",
            blue: "#4385be",
        },
        "flexoki-light" => PaletteSpec {
            is_dark: false,
            surface: "#fffcf0",
            surface_dim: "#f2f0e5",
            surface_bright: "#ffffff",
            surface_container_lowest: "#ffffff",
            surface_container_low: "#f2f0e5",
            surface_container: "#e6e4d9",
            surface_container_high: "#dad8ce",
            surface_container_highest: "#cecdc3",
            on_surface: "#100f0f",
            on_surface_variant: "#6f6e69",
            outline: "#878580",
            outline_variant: "#dad8ce",
            primary: "#205ea6",
            secondary: "#5e409d",
            tertiary: "#24837b",
            error: "#af3029",
            green: "#66800b",
            yellow: "#ad8301",
            blue: "#205ea6",
        },
        // Default: Catppuccin Mocha
        _ => PaletteSpec {
            is_dark: true,
            surface: "#1e1e2e",
            surface_dim: "#181825",
            surface_bright: "#45475a",
            surface_container_lowest: "#11111b",
            surface_container_low: "#181825",
            surface_container: "#313244",
            surface_container_high: "#45475a",
            surface_container_highest: "#585b70",
            on_surface: "#cdd6f4",
            on_surface_variant: "#bac2de",
            outline: "#6c7086",
            outline_variant: "#45475a",
            primary: catppuccin_accent_hex("catppuccin-mocha", accent_id),
            secondary: "#89b4fa",
            tertiary: "#94e2d5",
            error: "#f38ba8",
            green: "#a6e3a1",
            yellow: "#f9e2af",
            blue: "#89dceb",
        },
    };
    build_from_spec(spec, reduced_motion, font_scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_built_in_preset_passes_wcag_aa() {
        for preset in PRESETS {
            let theme = resolve_preset(preset.id, "mauve", false, 1.0);
            let surface_ratio = contrast_ratio(theme.on_surface, theme.surface);
            assert!(
                surface_ratio >= 4.5,
                "preset {} on_surface/surface ratio {surface_ratio:.2} < 4.5",
                preset.id
            );
            let primary_ratio = contrast_ratio(theme.on_primary, theme.primary);
            assert!(
                primary_ratio >= 4.5,
                "preset {} on_primary/primary ratio {primary_ratio:.2} < 4.5",
                preset.id
            );
            let log_ratio = contrast_ratio(theme.log_info, theme.surface_container_lowest);
            assert!(
                log_ratio >= 4.5,
                "preset {} log_info/surface_container_lowest ratio {log_ratio:.2} < 4.5",
                preset.id
            );
        }
    }

    #[test]
    fn catppuccin_accents_all_pass_wcag_aa() {
        for flavor in [
            "catppuccin-mocha",
            "catppuccin-macchiato",
            "catppuccin-frappe",
            "catppuccin-latte",
        ] {
            for acc in CATPPUCCIN_ACCENTS {
                let theme = resolve_preset(flavor, acc.id, false, 1.0);
                assert!(
                    contrast_ratio(theme.on_primary, theme.primary) >= 4.5,
                    "{flavor} accent {} failed on_primary/primary AA",
                    acc.id
                );
            }
        }
    }
}

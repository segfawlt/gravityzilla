use serde_json::Value;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const REQUIRED_COLOR_KEYS: [&str; 13] = [
    "surface",
    "surface_container_low",
    "surface_container",
    "surface_container_high",
    "surface_container_highest",
    "on_surface",
    "on_surface_variant",
    "outline",
    "outline_variant",
    "primary",
    "secondary",
    "tertiary",
    "error",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RgbColor(pub u8, pub u8, pub u8);

impl RgbColor {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self(r, g, b)
    }

    pub fn from_hex(raw: &str) -> Option<Self> {
        let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
        if !s.is_ascii() {
            return None;
        }
        match s.len() {
            6 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                Some(Self(r, g, b))
            }
            3 => {
                let r = u8::from_str_radix(&s[0..1], 16).ok()?;
                let g = u8::from_str_radix(&s[1..2], 16).ok()?;
                let b = u8::from_str_radix(&s[2..3], 16).ok()?;
                Some(Self(r * 17, g * 17, b * 17))
            }
            _ => None,
        }
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    pub fn mix(self, tint: Self, weight: f64) -> Self {
        let w = if weight.is_finite() {
            weight.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let inv = 1.0 - w;
        let r = (f64::from(self.0) * inv + f64::from(tint.0) * w)
            .round()
            .clamp(0.0, 255.0) as u8;
        let g = (f64::from(self.1) * inv + f64::from(tint.1) * w)
            .round()
            .clamp(0.0, 255.0) as u8;
        let b = (f64::from(self.2) * inv + f64::from(tint.2) * w)
            .round()
            .clamp(0.0, 255.0) as u8;
        Self(r, g, b)
    }

    pub fn luminance(self) -> f64 {
        0.299 * f64::from(self.0) + 0.587 * f64::from(self.1) + 0.114 * f64::from(self.2)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalOscPalette {
    pub foreground: RgbColor,
    pub background: RgbColor,
    pub ansi: [Option<RgbColor>; 8],
}

pub fn surfaces_match(a: RgbColor, b: RgbColor) -> bool {
    a.0.abs_diff(b.0) <= 3 && a.1.abs_diff(b.1) <= 3 && a.2.abs_diff(b.2) <= 3
}

pub fn dms_matches_palette(
    bg: RgbColor,
    ansi: &[Option<RgbColor>; 8],
    dms: &DmsPaletteInput,
) -> bool {
    if !surfaces_match(bg, dms.surface) {
        return false;
    }
    if let Some(c6) = ansi[6]
        && !surfaces_match(c6, dms.color6)
    {
        return false;
    }
    if let Some(c4) = ansi[4]
        && !surfaces_match(c4, dms.color4)
    {
        return false;
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmsPaletteInput {
    pub mode: ThemeMode,
    pub surface: RgbColor,
    pub surface_container_low: RgbColor,
    pub surface_container: RgbColor,
    pub surface_container_high: RgbColor,
    pub surface_container_highest: RgbColor,
    pub on_surface: RgbColor,
    pub on_surface_variant: RgbColor,
    pub outline: RgbColor,
    pub outline_variant: RgbColor,
    pub primary: RgbColor,
    pub secondary: RgbColor,
    pub tertiary: RgbColor,
    pub error: RgbColor,
    pub color0: RgbColor,
    pub color1: RgbColor,
    pub color2: RgbColor,
    pub color3: RgbColor,
    pub color4: RgbColor,
    pub color5: RgbColor,
    pub color6: RgbColor,
    pub color7: RgbColor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPalette {
    pub mode: ThemeMode,
    pub no_bg: bool,
    pub source: Option<String>,
    pub canvas_bg: RgbColor,
    pub modal_bg: RgbColor,
    pub selected_bg: RgbColor,
    pub toast_bg: RgbColor,
    pub user_msg_bg: RgbColor,
    pub rule_fg: RgbColor,
    pub focus_rule_fg: RgbColor,
    pub accent_primary: RgbColor,
    pub accent_secondary: RgbColor,
    pub accent_tertiary: RgbColor,
    pub text_primary: RgbColor,
    pub text_muted: RgbColor,
    pub text_faint: RgbColor,
    pub alert_red: RgbColor,
    pub alert_amber: RgbColor,
    pub alert_green: RgbColor,
    pub tint_warning_bg: RgbColor,
    pub tint_success_bg: RgbColor,
    pub tint_error_bg: RgbColor,
}

pub fn build_surface_ramp(bg: RgbColor, is_dark: bool) -> [RgbColor; 13] {
    let l = bg.luminance();
    let mut ramp = [bg; 13];
    for (k, slot) in ramp.iter_mut().enumerate().skip(1) {
        let f = k as f64 / 12.0;
        *slot = if is_dark && l < 10.0 {
            let m = (f * 0.4 * 255.0).floor().clamp(0.0, 255.0) as u8;
            RgbColor(m, m, m)
        } else if !is_dark && l > 245.0 {
            let m = (255.0 - f * 0.4 * 255.0).floor().clamp(0.0, 255.0) as u8;
            RgbColor(m, m, m)
        } else {
            let target_l = if is_dark {
                l + (255.0 - l) * f * 0.4
            } else {
                l * (1.0 - f * 0.4)
            };
            let factor = target_l / l;
            let r = (f64::from(bg.0) * factor).floor().clamp(0.0, 255.0) as u8;
            let g = (f64::from(bg.1) * factor).floor().clamp(0.0, 255.0) as u8;
            let b = (f64::from(bg.2) * factor).floor().clamp(0.0, 255.0) as u8;
            RgbColor(r, g, b)
        };
    }
    ramp
}

fn parse_mode_str(raw: &str) -> Option<ThemeMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeMode::Dark),
        "light" => Some(ThemeMode::Light),
        _ => None,
    }
}

pub fn parse_dms_colors_json(raw: &str, mode_override: Option<ThemeMode>) -> Option<DmsPaletteInput> {
    let root: Value = serde_json::from_str(raw).ok()?;
    let mode = mode_override
        .or_else(|| root.get("mode").and_then(Value::as_str).and_then(parse_mode_str))
        .unwrap_or(ThemeMode::Dark);
    let mode_key = match mode {
        ThemeMode::Dark => "dark",
        ThemeMode::Light => "light",
    };

    let colors_obj = root.get("colors")?.get(mode_key)?.as_object()?;
    for key in REQUIRED_COLOR_KEYS {
        let hex = colors_obj.get(key).and_then(Value::as_str)?;
        RgbColor::from_hex(hex)?;
    }

    let get_color = |key: &str| -> Option<RgbColor> {
        let hex = colors_obj.get(key)?.as_str()?;
        RgbColor::from_hex(hex)
    };

    let dank16 = root.get("dank16")?.as_object()?;
    let get_ansi = |idx: usize| -> Option<RgbColor> {
        let key = format!("color{idx}");
        let entry = dank16.get(&key)?;
        if let Some(hex) = entry.as_str() {
            return RgbColor::from_hex(hex);
        }
        let obj = entry.as_object()?;
        let hex = obj
            .get(mode_key)
            .or_else(|| obj.get("default"))
            .and_then(Value::as_str)?;
        RgbColor::from_hex(hex)
    };

    Some(DmsPaletteInput {
        mode,
        surface: get_color("surface")?,
        surface_container_low: get_color("surface_container_low")?,
        surface_container: get_color("surface_container")?,
        surface_container_high: get_color("surface_container_high")?,
        surface_container_highest: get_color("surface_container_highest")?,
        on_surface: get_color("on_surface")?,
        on_surface_variant: get_color("on_surface_variant")?,
        outline: get_color("outline")?,
        outline_variant: get_color("outline_variant")?,
        primary: get_color("primary")?,
        secondary: get_color("secondary")?,
        tertiary: get_color("tertiary")?,
        error: get_color("error")?,
        color0: get_ansi(0)?,
        color1: get_ansi(1)?,
        color2: get_ansi(2)?,
        color3: get_ansi(3)?,
        color4: get_ansi(4)?,
        color5: get_ansi(5)?,
        color6: get_ansi(6)?,
        color7: get_ansi(7)?,
    })
}

fn dms_input_from_terminal_colors(
    bg: RgbColor,
    fg: RgbColor,
    palette: [Option<RgbColor>; 8],
) -> Option<DmsPaletteInput> {
    let c0 = palette[0].unwrap_or(bg);
    let c1 = palette[1]?;
    let c2 = palette[2]?;
    let c3 = palette[3]?;
    let c4 = palette[4]?;
    let c5 = palette[5]?;
    let c6 = palette[6]?;
    let c7 = palette[7].unwrap_or(fg);

    let is_dark = bg.luminance() <= 127.5;
    let ramp = build_surface_ramp(bg, is_dark);

    Some(DmsPaletteInput {
        mode: if is_dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        surface: ramp[0],
        surface_container_low: ramp[1],
        surface_container: ramp[2],
        surface_container_high: ramp[3],
        surface_container_highest: ramp[4],
        on_surface: fg,
        on_surface_variant: fg.mix(bg, 0.32),
        outline: ramp[7],
        outline_variant: ramp[6],
        primary: c6,
        secondary: c4,
        tertiary: c5,
        error: c1,
        color0: c0,
        color1: c1,
        color2: c2,
        color3: c3,
        color4: c4,
        color5: c5,
        color6: c6,
        color7: c7,
    })
}

fn fill_missing_ansi_accents(is_dark: bool, palette: [Option<RgbColor>; 8]) -> [Option<RgbColor>; 8] {
    let defaults = if is_dark {
        [
            RgbColor::new(248, 113, 113),
            RgbColor::new(74, 222, 128),
            RgbColor::new(251, 191, 36),
            RgbColor::new(108, 168, 255),
            RgbColor::new(183, 148, 244),
            RgbColor::new(108, 168, 255),
        ]
    } else {
        [
            RgbColor::new(220, 38, 38),
            RgbColor::new(22, 163, 74),
            RgbColor::new(217, 119, 6),
            RgbColor::new(37, 99, 235),
            RgbColor::new(124, 58, 237),
            RgbColor::new(2, 132, 199),
        ]
    };
    let mut filled = palette;
    for (idx, default_color) in defaults.into_iter().enumerate() {
        let slot = &mut filled[idx + 1];
        if slot.is_none() {
            *slot = Some(default_color);
        }
    }
    filled
}

pub fn dms_input_from_osc(
    osc: &TerminalOscPalette,
    dms_candidate: Option<&DmsPaletteInput>,
) -> DmsPaletteInput {
    let is_dark = osc.background.luminance() <= 127.5;
    let mode = if is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };

    if let Some(dms) = dms_candidate
        && dms_matches_palette(osc.background, &osc.ansi, dms)
    {
        return DmsPaletteInput {
            mode,
            surface: osc.background,
            surface_container_low: dms.surface_container_low,
            surface_container: dms.surface_container,
            surface_container_high: dms.surface_container_high,
            surface_container_highest: dms.surface_container_highest,
            on_surface: osc.foreground,
            on_surface_variant: dms.on_surface_variant,
            outline: dms.outline,
            outline_variant: dms.outline_variant,
            primary: dms.primary,
            secondary: dms.secondary,
            tertiary: dms.tertiary,
            error: dms.error,
            color0: osc.ansi[0].unwrap_or(dms.color0),
            color1: osc.ansi[1].unwrap_or(dms.color1),
            color2: osc.ansi[2].unwrap_or(dms.color2),
            color3: osc.ansi[3].unwrap_or(dms.color3),
            color4: osc.ansi[4].unwrap_or(dms.color4),
            color5: osc.ansi[5].unwrap_or(dms.color5),
            color6: osc.ansi[6].unwrap_or(dms.color6),
            color7: osc.ansi[7].unwrap_or(dms.color7),
        };
    }

    let filled = fill_missing_ansi_accents(is_dark, osc.ansi);
    dms_input_from_terminal_colors(osc.background, osc.foreground, filled)
        .expect("ansi slots 1..=6 are filled")
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct PartialGhosttyColors {
    theme: Option<String>,
    background: Option<RgbColor>,
    foreground: Option<RgbColor>,
    palette: [Option<RgbColor>; 8],
}

fn strip_outer_quotes(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn parse_partial_ghostty(raw: &str) -> PartialGhosttyColors {
    let mut out = PartialGhosttyColors::default();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = strip_outer_quotes(val);
        match key {
            "theme" => {
                out.theme = if val.is_empty() {
                    None
                } else {
                    Some(val.to_string())
                };
            }
            "background" => {
                out.background = RgbColor::from_hex(val);
            }
            "foreground" => {
                out.foreground = RgbColor::from_hex(val);
            }
            "palette" => {
                if let Some((idx_str, hex_str)) = val.split_once('=')
                    && let Ok(idx) = idx_str.trim().parse::<usize>()
                    && idx < 8
                    && let Some(c) = RgbColor::from_hex(hex_str)
                {
                    out.palette[idx] = Some(c);
                }
            }
            _ => {}
        }
    }
    out
}

fn select_ghostty_theme_name(raw_theme: &str, preferred_mode: Option<ThemeMode>) -> Option<&str> {
    let trimmed = raw_theme.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut dark_name: Option<&str> = None;
    let mut light_name: Option<&str> = None;
    let mut saw_conditional = false;
    for part in trimmed.split(',') {
        let item = part.trim();
        if let Some(rest) = item.strip_prefix("dark:") {
            saw_conditional = true;
            let name = rest.trim();
            if !name.is_empty() {
                dark_name = Some(name);
            }
        } else if let Some(rest) = item.strip_prefix("light:") {
            saw_conditional = true;
            let name = rest.trim();
            if !name.is_empty() {
                light_name = Some(name);
            }
        }
    }
    if saw_conditional {
        match preferred_mode.unwrap_or(ThemeMode::Dark) {
            ThemeMode::Dark => dark_name.or(light_name),
            ThemeMode::Light => light_name.or(dark_name),
        }
    } else {
        Some(trimmed)
    }
}

fn is_safe_ghostty_theme_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') {
        return false;
    }
    !Path::new(name)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
}

fn resolve_ghostty_theme_path_in_dirs(
    name: &str,
    search_dirs: &[PathBuf],
    home: Option<&Path>,
) -> Option<PathBuf> {
    if !is_safe_ghostty_theme_name(name) {
        return None;
    }
    let candidate_paths: Vec<PathBuf> = if Path::new(name).is_absolute() {
        vec![PathBuf::from(name)]
    } else {
        search_dirs.iter().map(|d| d.join(name)).collect()
    };
    for cand in candidate_paths {
        if crate::terminal_io::is_protected_attachment_path(&cand, home) {
            continue;
        }
        if let Ok(meta) = fs::metadata(&cand)
            && meta.is_file()
        {
            return Some(cand);
        }
    }
    None
}

fn ghostty_theme_search_dirs(xdg_config: &Path, xdg_data: &Path) -> Vec<PathBuf> {
    vec![
        xdg_config.join("ghostty/themes"),
        xdg_data.join("ghostty/themes"),
        PathBuf::from("/usr/local/share/ghostty/themes"),
        PathBuf::from("/usr/share/ghostty/themes"),
    ]
}

fn file_mtime_if_safe(path: &Path, home: Option<&Path>) -> Option<SystemTime> {
    if crate::terminal_io::is_protected_attachment_path(path, home) {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    meta.modified().ok()
}

fn resolve_ghostty_palette_from_config(
    config_path: &Path,
    dankcolors_fallback: &Path,
    search_dirs: &[PathBuf],
    home: Option<&Path>,
    preferred_mode: Option<ThemeMode>,
) -> Option<(SystemTime, PathBuf, DmsPaletteInput, [Option<RgbColor>; 8])> {
    if let Some(cfg_mtime) = file_mtime_if_safe(config_path, home)
        && let Some(cfg_raw) = read_theme_file_bounded(config_path)
    {
        let cfg = parse_partial_ghostty(&cfg_raw);
        let mut merged = PartialGhosttyColors::default();
        let mut effective_mtime = cfg_mtime;
        let mut source_path = config_path.to_path_buf();

        if let Some(ref raw_theme) = cfg.theme
            && let Some(theme_name) = select_ghostty_theme_name(raw_theme, preferred_mode)
            && let Some(theme_path) = resolve_ghostty_theme_path_in_dirs(theme_name, search_dirs, home)
            && let Some(theme_mtime) = file_mtime_if_safe(&theme_path, home)
            && let Some(theme_raw) = read_theme_file_bounded(&theme_path)
        {
            merged = parse_partial_ghostty(&theme_raw);
            effective_mtime = cfg_mtime.max(theme_mtime);
            source_path = theme_path;
        }

        if let Some(bg) = cfg.background {
            merged.background = Some(bg);
        }
        if let Some(fg) = cfg.foreground {
            merged.foreground = Some(fg);
        }
        for (idx, c) in cfg.palette.into_iter().enumerate() {
            if c.is_some() {
                merged.palette[idx] = c;
            }
        }

        if let (Some(bg), Some(fg)) = (merged.background, merged.foreground) {
            let filled = fill_missing_ansi_accents(bg.luminance() <= 127.5, merged.palette);
            if let Some(parsed) = dms_input_from_terminal_colors(bg, fg, filled) {
                return Some((effective_mtime, source_path, parsed, merged.palette));
            }
        }
    }

    let fb_mtime = file_mtime_if_safe(dankcolors_fallback, home)?;
    let fb_raw = read_theme_file_bounded(dankcolors_fallback)?;
    let fb_partial = parse_partial_ghostty(&fb_raw);
    let bg = fb_partial.background?;
    let fg = fb_partial.foreground?;
    let parsed = dms_input_from_terminal_colors(bg, fg, fb_partial.palette)?;
    Some((
        fb_mtime,
        dankcolors_fallback.to_path_buf(),
        parsed,
        fb_partial.palette,
    ))
}

pub fn parse_ghostty_theme(raw: &str) -> Option<DmsPaletteInput> {
    let parsed = parse_partial_ghostty(raw);
    dms_input_from_terminal_colors(parsed.background?, parsed.foreground?, parsed.palette)
}

pub fn palette_from_dms(input: &DmsPaletteInput, source: Option<String>, no_bg: bool) -> UiPalette {
    let modal_bg = if input.surface_container != input.surface_container_high {
        input.surface_container
    } else {
        input.surface_container_low
    };
    let toast_bg = if input.surface_container_highest != input.surface_container_high {
        input.surface_container_highest
    } else {
        input.surface_container_high.mix(input.primary, 0.14)
    };
    let user_msg_bg = if input.surface_container != input.surface_container_high {
        input.surface_container
    } else {
        input.surface_container_low
    };
    let tint_weight = if input.mode == ThemeMode::Dark {
        0.18
    } else {
        0.12
    };

    UiPalette {
        mode: input.mode,
        no_bg,
        source,
        canvas_bg: input.surface,
        modal_bg,
        selected_bg: input.surface_container_high,
        toast_bg,
        user_msg_bg,
        rule_fg: input.outline_variant,
        focus_rule_fg: input.primary,
        accent_primary: input.primary,
        accent_secondary: input.color4,
        accent_tertiary: input.tertiary,
        text_primary: input.on_surface,
        text_muted: input.on_surface_variant,
        text_faint: input.outline,
        alert_red: input.color1,
        alert_amber: input.color3,
        alert_green: input.color2,
        tint_warning_bg: modal_bg.mix(input.color3, tint_weight),
        tint_success_bg: modal_bg.mix(input.color2, tint_weight),
        tint_error_bg: modal_bg.mix(input.color1, tint_weight),
    }
}

pub fn default_ghostty_fallback_palette(no_bg: bool) -> UiPalette {
    let modal_bg = RgbColor::new(15, 17, 23);
    let alert_red = RgbColor::new(248, 113, 113);
    let alert_amber = RgbColor::new(251, 191, 36);
    let alert_green = RgbColor::new(74, 222, 128);

    UiPalette {
        mode: ThemeMode::Dark,
        no_bg,
        source: None,
        canvas_bg: RgbColor::new(11, 12, 15),
        modal_bg,
        selected_bg: RgbColor::new(20, 29, 43),
        toast_bg: RgbColor::new(24, 34, 52),
        user_msg_bg: RgbColor::new(17, 20, 28),
        rule_fg: RgbColor::new(36, 41, 54),
        focus_rule_fg: RgbColor::new(108, 168, 255),
        accent_primary: RgbColor::new(108, 168, 255),
        accent_secondary: RgbColor::new(183, 148, 244),
        accent_tertiary: RgbColor::new(183, 148, 244),
        text_primary: RgbColor::new(226, 232, 240),
        text_muted: RgbColor::new(124, 133, 152),
        text_faint: RgbColor::new(86, 94, 112),
        alert_red,
        alert_amber,
        alert_green,
        tint_warning_bg: modal_bg.mix(alert_amber, 0.18),
        tint_success_bg: modal_bg.mix(alert_green, 0.18),
        tint_error_bg: modal_bg.mix(alert_red, 0.18),
    }
}

struct ThemeEnvPaths {
    home: PathBuf,
    xdg_config: PathBuf,
    xdg_data: PathBuf,
    dms_paths: Vec<PathBuf>,
    ghostty_config_path: PathBuf,
    ghostty_dankcolors_path: PathBuf,
}

fn default_theme_env_paths() -> ThemeEnvPaths {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let xdg_cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".cache"));
    let xdg_config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let xdg_data = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));

    let mut dms_paths = Vec::new();
    for cand in [
        xdg_cache.join("dms/dms-colors.json"),
        xdg_cache.join("DankMaterialShell/dms-colors.json"),
        xdg_config.join("DankMaterialShell/dms-colors.json"),
    ] {
        if !dms_paths.contains(&cand) {
            dms_paths.push(cand);
        }
    }
    let ghostty_config_path = xdg_config.join("ghostty/config");
    let ghostty_dankcolors_path = xdg_config.join("ghostty/themes/dankcolors");
    ThemeEnvPaths {
        home,
        xdg_config,
        xdg_data,
        dms_paths,
        ghostty_config_path,
        ghostty_dankcolors_path,
    }
}

pub fn default_theme_candidate_paths() -> (Vec<PathBuf>, PathBuf) {
    let env = default_theme_env_paths();
    (env.dms_paths, env.ghostty_dankcolors_path)
}

pub fn theme_fingerprint_from_paths(
    dms_paths: &[PathBuf],
    ghostty_path: &Path,
) -> Option<(String, u128)> {
    let mut best: Option<(u128, String)> = None;

    for path in dms_paths {
        let Some(mtime) = file_mtime_if_safe(path, None) else {
            continue;
        };
        let nanos = mtime
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let replace = match &best {
            None => true,
            Some((best_nanos, _)) => nanos > *best_nanos,
        };
        if replace {
            best = Some((nanos, path.to_string_lossy().into_owned()));
        }
    }

    if let Some(mtime) = file_mtime_if_safe(ghostty_path, None) {
        let nanos = mtime
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let replace = match &best {
            None => true,
            Some((best_nanos, _)) => nanos > *best_nanos,
        };
        if replace {
            best = Some((nanos, ghostty_path.to_string_lossy().into_owned()));
        }
    }

    best.map(|(nanos, path_str)| (path_str, nanos))
}

fn collect_theme_fingerprint(env: &ThemeEnvPaths) -> Option<Vec<(PathBuf, u128)>> {
    let home = Some(env.home.as_path());
    let mut candidates = env.dms_paths.clone();
    candidates.push(env.ghostty_config_path.clone());
    if let Some(cfg_raw) = (!crate::terminal_io::is_protected_attachment_path(
        &env.ghostty_config_path,
        home,
    ))
    .then(|| read_theme_file_bounded(&env.ghostty_config_path))
    .flatten()
    {
        let cfg = parse_partial_ghostty(&cfg_raw);
        if let Some(ref raw_theme) = cfg.theme {
            let search_dirs = ghostty_theme_search_dirs(&env.xdg_config, &env.xdg_data);
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                if let Some(name) = select_ghostty_theme_name(raw_theme, Some(mode))
                    && let Some(path) = resolve_ghostty_theme_path_in_dirs(name, &search_dirs, home)
                {
                    candidates.push(path);
                }
            }
        }
    }
    candidates.push(env.ghostty_dankcolors_path.clone());

    let mut entries = Vec::new();
    for path in candidates {
        if let Some(mtime) = file_mtime_if_safe(&path, home) {
            let nanos = mtime
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            entries.push((path, nanos));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.dedup_by(|a, b| a.0 == b.0);
    if entries.is_empty() {
        None
    } else {
        Some(entries)
    }
}

pub fn live_theme_fingerprint() -> Option<Vec<(PathBuf, u128)>> {
    let env = default_theme_env_paths();
    collect_theme_fingerprint(&env)
}

fn find_newest_dms_palette(
    dms_paths: &[PathBuf],
    home: Option<&Path>,
    mode_override: Option<ThemeMode>,
) -> Option<(SystemTime, PathBuf, DmsPaletteInput)> {
    let mut best_dms: Option<(SystemTime, PathBuf, DmsPaletteInput)> = None;
    for path in dms_paths {
        let Some(mtime) = file_mtime_if_safe(path, home) else {
            continue;
        };
        let Some(raw) = read_theme_file_bounded(path) else {
            continue;
        };
        let Some(parsed) = parse_dms_colors_json(&raw, mode_override) else {
            continue;
        };
        let replace = match &best_dms {
            None => true,
            Some((best_mtime, _, _)) => mtime > *best_mtime,
        };
        if replace {
            best_dms = Some((mtime, path.clone(), parsed));
        }
    }
    best_dms
}

pub fn load_live_palette_from_paths(
    dms_paths: &[PathBuf],
    ghostty_path: &Path,
    no_bg: bool,
) -> UiPalette {
    let best_dms = find_newest_dms_palette(dms_paths, None, None);
    let ghostty = file_mtime_if_safe(ghostty_path, None)
        .and_then(|mtime| read_theme_file_bounded(ghostty_path).map(|raw| (mtime, raw)))
        .and_then(|(mtime, raw)| {
            let partial = parse_partial_ghostty(&raw);
            let parsed =
                dms_input_from_terminal_colors(partial.background?, partial.foreground?, partial.palette)?;
            Some((mtime, parsed, partial.palette))
        });

    match (best_dms, ghostty) {
        (Some((best_dms_mtime, dms_path, dms_parsed)), Some((g_mtime, g_parsed, g_ansi))) => {
            if dms_matches_palette(g_parsed.surface, &g_ansi, &dms_parsed) {
                return palette_from_dms(
                    &dms_parsed,
                    Some(dms_path.to_string_lossy().into_owned()),
                    no_bg,
                );
            }
            if g_mtime > best_dms_mtime {
                palette_from_dms(
                    &g_parsed,
                    Some(ghostty_path.to_string_lossy().into_owned()),
                    no_bg,
                )
            } else {
                palette_from_dms(
                    &dms_parsed,
                    Some(dms_path.to_string_lossy().into_owned()),
                    no_bg,
                )
            }
        }
        (Some((_, dms_path, dms_parsed)), None) => palette_from_dms(
            &dms_parsed,
            Some(dms_path.to_string_lossy().into_owned()),
            no_bg,
        ),
        (None, Some((_, g_parsed, _))) => palette_from_dms(
            &g_parsed,
            Some(ghostty_path.to_string_lossy().into_owned()),
            no_bg,
        ),
        (None, None) => default_ghostty_fallback_palette(no_bg),
    }
}

const MAX_THEME_FILE_BYTES: usize = 256 * 1024;

fn read_theme_file_bounded(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_THEME_FILE_BYTES as u64 {
        return None;
    }
    let mut buf = String::new();
    file.take(MAX_THEME_FILE_BYTES as u64 + 1)
        .read_to_string(&mut buf)
        .ok()?;
    if buf.len() > MAX_THEME_FILE_BYTES {
        return None;
    }
    Some(buf)
}

fn env_no_bg() -> bool {
    std::env::var("AGY_NO_BG").is_ok_and(|v| v == "1")
        || std::env::var("TERM").is_ok_and(|v| v == "dumb")
}

fn resolve_disk_dms_input(env: &ThemeEnvPaths) -> Option<(PathBuf, DmsPaletteInput)> {
    let home = Some(env.home.as_path());
    let best_dms = find_newest_dms_palette(&env.dms_paths, home, None);
    let search_dirs = ghostty_theme_search_dirs(&env.xdg_config, &env.xdg_data);
    let preferred_mode = best_dms.as_ref().map(|(_, _, d)| d.mode);
    let ghostty = resolve_ghostty_palette_from_config(
        &env.ghostty_config_path,
        &env.ghostty_dankcolors_path,
        &search_dirs,
        home,
        preferred_mode,
    );

    match (best_dms, ghostty) {
        (Some((dms_mtime, dms_path, dms_parsed)), Some((g_mtime, g_path, g_parsed, g_ansi))) => {
            if dms_matches_palette(g_parsed.surface, &g_ansi, &dms_parsed) {
                return Some((dms_path, dms_parsed));
            }
            let in_ghostty = std::env::var("TERM_PROGRAM")
                .is_ok_and(|v| v.eq_ignore_ascii_case("ghostty"))
                || std::env::var("TERM").is_ok_and(|v| v == "xterm-ghostty");
            if in_ghostty || g_mtime > dms_mtime {
                Some((g_path, g_parsed))
            } else {
                Some((dms_path, dms_parsed))
            }
        }
        (Some((_, dms_path, dms_parsed)), None) => Some((dms_path, dms_parsed)),
        (None, Some((_, g_path, g_parsed, _))) => Some((g_path, g_parsed)),
        (None, None) => None,
    }
}

fn resolve_osc_palette(env: &ThemeEnvPaths, osc: TerminalOscPalette, no_bg: bool) -> UiPalette {
    let home = Some(env.home.as_path());
    let osc_mode = if osc.background.luminance() <= 127.5 {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    let best_dms = find_newest_dms_palette(&env.dms_paths, home, Some(osc_mode));
    let dms_ref = best_dms.as_ref().map(|(_, _, p)| p);
    let matched = dms_ref.is_some_and(|dms| dms_matches_palette(osc.background, &osc.ansi, dms));
    let input = dms_input_from_osc(&osc, dms_ref);
    let source = if matched && let Some((_, dms_path, _)) = best_dms {
        Some(format!("tty+{}", dms_path.display()))
    } else {
        Some("tty-osc".to_string())
    };
    palette_from_dms(&input, source, no_bg)
}

pub fn load_live_palette_with_terminal(terminal_palette: Option<TerminalOscPalette>) -> UiPalette {
    let no_bg = env_no_bg();
    let env = default_theme_env_paths();

    if let Some(osc) = terminal_palette {
        return resolve_osc_palette(&env, osc, no_bg);
    }

    match resolve_disk_dms_input(&env) {
        Some((path, input)) => {
            palette_from_dms(&input, Some(path.to_string_lossy().into_owned()), no_bg)
        }
        None => default_ghostty_fallback_palette(no_bg),
    }
}

pub fn resolve_initial_live_palette(
    terminal_palette: Option<TerminalOscPalette>,
) -> (UiPalette, bool) {
    let no_bg = env_no_bg();
    let env = default_theme_env_paths();

    match terminal_palette {
        Some(osc) => {
            let palette = resolve_osc_palette(&env, osc, no_bg);
            let follow_disk = resolve_disk_dms_input(&env).is_some_and(|(_, disk_input)| {
                dms_matches_palette(osc.background, &osc.ansi, &disk_input)
            });
            (palette, follow_disk)
        }
        None => {
            let palette = match resolve_disk_dms_input(&env) {
                Some((path, input)) => {
                    palette_from_dms(&input, Some(path.to_string_lossy().into_owned()), no_bg)
                }
                None => default_ghostty_fallback_palette(no_bg),
            };
            (palette, true)
        }
    }
}

pub fn load_live_palette() -> UiPalette {
    load_live_palette_with_terminal(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    fn sample_dms_json(mode: &str, sc: &str, sch: &str, scl: &str) -> String {
        format!(
            r##"{{
  "mode": "{mode}",
  "colors": {{
    "dark": {{
      "surface": "#101218",
      "surface_container_low": "{scl}",
      "surface_container": "{sc}",
      "surface_container_high": "{sch}",
      "surface_container_highest": "#2c3140",
      "on_surface": "#e6eaf2",
      "on_surface_variant": "#a0a8b8",
      "outline": "#5e677a",
      "outline_variant": "#323846",
      "primary": "#7aa2f7",
      "secondary": "#bb9af7",
      "tertiary": "#7dcfff",
      "error": "#f7768e"
    }},
    "light": {{
      "surface": "#fafbfd",
      "surface_container_low": "#f0f2f7",
      "surface_container": "#e6e9f0",
      "surface_container_high": "#dce0ea",
      "surface_container_highest": "#cfd5e2",
      "on_surface": "#1a1f2c",
      "on_surface_variant": "#4b5568",
      "outline": "#7b8496",
      "outline_variant": "#c2c8d6",
      "primary": "#2563eb",
      "secondary": "#7c3aed",
      "tertiary": "#0284c7",
      "error": "#dc2626"
    }}
  }},
  "dank16": {{
    "color0": {{"dark": "#15161e", "default": "#111111"}},
    "color1": {{"dark": "#f7768e", "default": "#dc2626"}},
    "color2": {{"dark": "#9ece6a", "default": "#16a34a"}},
    "color3": {{"dark": "#e0af68", "default": "#d97706"}},
    "color4": {{"dark": "#7aa2f7", "default": "#2563eb"}},
    "color5": {{"dark": "#bb9af7", "default": "#7c3aed"}},
    "color6": {{"dark": "#7dcfff", "default": "#0284c7"}},
    "color7": {{"dark": "#c0caf5", "default": "#1a1f2c"}}
  }}
}}"##
        )
    }

    #[test]
    fn parses_dms_json_dark_and_light() {
        let raw = sample_dms_json("dark", "#1a1e29", "#232836", "#151821");
        let dark = parse_dms_colors_json(&raw, None).expect("dark dms json");
        assert_eq!(dark.mode, ThemeMode::Dark);
        assert_eq!(dark.surface, RgbColor::from_hex("#101218").unwrap());
        assert_eq!(dark.color1, RgbColor::from_hex("#f7768e").unwrap());

        let light = parse_dms_colors_json(&raw, Some(ThemeMode::Light)).expect("light override");
        assert_eq!(light.mode, ThemeMode::Light);
        assert_eq!(light.surface, RgbColor::from_hex("#fafbfd").unwrap());
        assert_eq!(light.color1, RgbColor::from_hex("#dc2626").unwrap());

        let pal_light = palette_from_dms(&light, None, false);
        assert_eq!(
            pal_light.tint_warning_bg,
            pal_light.modal_bg.mix(light.color3, 0.12)
        );
    }

    #[test]
    fn parses_ghostty_dankcolors_sample() {
        let raw = r##"
# Ghostty dankcolors comment
background = #0b0c0f
foreground = #e2e8f0
palette = 1=#f87171
palette = 2 = #4ade80
palette = 3=#fbbf24
palette = 4=#60a5fa
palette = 5=#c084fc
palette = 6=#22d3ee
"##;
        let parsed = parse_ghostty_theme(raw).expect("ghostty theme");
        assert_eq!(parsed.mode, ThemeMode::Dark);
        assert_eq!(parsed.color0, RgbColor::from_hex("#0b0c0f").unwrap());
        assert_eq!(parsed.color7, RgbColor::from_hex("#e2e8f0").unwrap());
        assert_eq!(parsed.primary, RgbColor::from_hex("#22d3ee").unwrap());
        assert_eq!(parsed.secondary, RgbColor::from_hex("#60a5fa").unwrap());
        assert_eq!(parsed.tertiary, RgbColor::from_hex("#c084fc").unwrap());
        assert_eq!(parsed.error, RgbColor::from_hex("#f87171").unwrap());
        assert_eq!(
            parsed.on_surface_variant,
            parsed.on_surface.mix(parsed.surface, 0.32)
        );
    }

    #[test]
    fn collision_falls_back_to_surface_container_low() {
        let raw = sample_dms_json("dark", "#232836", "#232836", "#141720");
        let parsed = parse_dms_colors_json(&raw, None).expect("parsed");
        let pal = palette_from_dms(&parsed, None, true);
        assert!(pal.no_bg);
        assert_eq!(pal.modal_bg, RgbColor::from_hex("#141720").unwrap());
        assert_eq!(pal.selected_bg, RgbColor::from_hex("#232836").unwrap());
        assert_ne!(pal.modal_bg, pal.selected_bg);
    }

    #[test]
    fn toast_and_user_msg_bg_avoid_selected_bg_collision() {
        let raw = sample_dms_json("dark", "#232836", "#232836", "#141720");
        let mut parsed = parse_dms_colors_json(&raw, None).expect("parsed");
        parsed.surface_container_highest = parsed.surface_container_high;

        let pal = palette_from_dms(&parsed, None, false);
        assert_ne!(pal.toast_bg, pal.selected_bg);
        assert_ne!(pal.user_msg_bg, pal.selected_bg);
        assert_eq!(
            pal.toast_bg,
            parsed.surface_container_high.mix(parsed.primary, 0.14)
        );
        assert_eq!(pal.user_msg_bg, parsed.surface_container_low);

        let fallback = default_ghostty_fallback_palette(false);
        assert_ne!(fallback.toast_bg, fallback.selected_bg);
    }

    #[test]
    fn theme_fingerprint_from_paths_tracks_newest_without_reading() {
        let dir = std::env::temp_dir().join(format!("agy-dms-fp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let p_missing = dir.join("missing.json");
        let g_path = dir.join("dankcolors");
        assert_eq!(
            theme_fingerprint_from_paths(std::slice::from_ref(&p_missing), &g_path),
            None
        );

        fs::write(&g_path, "not even read").unwrap();
        let fp_ghostty = theme_fingerprint_from_paths(&[p_missing], &g_path).expect("ghostty fp");
        assert_eq!(fp_ghostty.0, g_path.to_string_lossy());

        let p_old = dir.join("old.json");
        let p_new = dir.join("new.json");
        fs::write(&p_old, "{invalid json}").unwrap();
        thread::sleep(Duration::from_millis(20));
        fs::write(&p_new, "{still not parsed}").unwrap();

        let fp_dms = theme_fingerprint_from_paths(&[p_old, p_new.clone()], &g_path).expect("dms fp");
        assert_eq!(fp_dms.0, p_new.to_string_lossy());
        assert!(fp_dms.1 >= fp_ghostty.1);

        thread::sleep(Duration::from_millis(20));
        fs::write(&g_path, "newer ghostty").unwrap();
        let fp_newer_g =
            theme_fingerprint_from_paths(&[p_new], &g_path).expect("newer ghostty fp");
        assert_eq!(fp_newer_g.0, g_path.to_string_lossy());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_theme_paths_omit_xdg_state_dms_colors() {
        let (dms_paths, ghostty_path) = default_theme_candidate_paths();
        assert!(!dms_paths.iter().any(|p| {
            let s = p.to_string_lossy();
            s.contains("/state/dms/dms-colors.json")
                || s.ends_with("state/dms/dms-colors.json")
        }));
        assert!(dms_paths.iter().any(|p| p.ends_with("dms/dms-colors.json")));
        assert!(ghostty_path.ends_with("ghostty/themes/dankcolors"));
    }

    #[test]
    fn ghostty_config_resolution_supports_conditionals_overrides_and_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!(
            "agy-ghostty-cfg-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let themes = dir.join("ghostty/themes");
        fs::create_dir_all(&themes).unwrap();
        let dark_path = themes.join("DarkOne");
        let light_path = themes.join("LightOne");
        let dank_path = themes.join("dankcolors");
        fs::write(
            &dark_path,
            "background = #0c0e12\nforeground = #f8f7fd\npalette = 1=#ff729a\npalette = 2=#7efc90\npalette = 3=#fff872\npalette = 4=#7da6ef\npalette = 5=#7da1df\npalette = 6=#98bcfc\n",
        )
        .unwrap();
        fs::write(
            &light_path,
            "background = #f6f6fb\nforeground = #2a2b30\npalette = 1=#a9121f\npalette = 2=#0d691a\npalette = 3=#736f00\npalette = 4=#2b5694\npalette = 5=#486ea7\npalette = 6=#2e558d\n",
        )
        .unwrap();
        fs::write(
            &dank_path,
            "background = #101010\nforeground = #eeeeee\npalette = 1=#ff0000\npalette = 2=#00ff00\npalette = 3=#ffff00\npalette = 4=#0000ff\npalette = 5=#ff00ff\npalette = 6=#00ffff\n",
        )
        .unwrap();

        let cfg_path = dir.join("ghostty/config");
        fs::write(
            &cfg_path,
            "theme = \"dark:DarkOne,light:LightOne\"\nbackground = #0d1016\npalette = 6=#88aaff\n",
        )
        .unwrap();

        let search_dirs = vec![themes.clone()];
        let (_, src_dark, dark_p, _) = resolve_ghostty_palette_from_config(
            &cfg_path,
            &dank_path,
            &search_dirs,
            None,
            Some(ThemeMode::Dark),
        )
        .expect("dark theme");
        assert_eq!(src_dark, dark_path);
        assert_eq!(dark_p.surface, RgbColor::from_hex("#0d1016").unwrap());
        assert_eq!(dark_p.primary, RgbColor::from_hex("#88aaff").unwrap());

        let (_, src_light, light_p, _) = resolve_ghostty_palette_from_config(
            &cfg_path,
            &dank_path,
            &search_dirs,
            None,
            Some(ThemeMode::Light),
        )
        .expect("light theme");
        assert_eq!(src_light, light_path);
        assert_eq!(light_p.surface, RgbColor::from_hex("#0d1016").unwrap());
        assert_eq!(light_p.mode, ThemeMode::Dark);
        assert_eq!(light_p.primary, RgbColor::from_hex("#88aaff").unwrap());

        fs::write(&cfg_path, "theme = \"dark:DarkOne,light:LightOne\"\n").unwrap();
        let (_, src_light_pure, light_pure, _) = resolve_ghostty_palette_from_config(
            &cfg_path,
            &dank_path,
            &search_dirs,
            None,
            Some(ThemeMode::Light),
        )
        .expect("pure light theme");
        assert_eq!(src_light_pure, light_path);
        assert_eq!(light_pure.mode, ThemeMode::Light);
        assert_eq!(light_pure.surface, RgbColor::from_hex("#f6f6fb").unwrap());

        assert_eq!(
            resolve_ghostty_theme_path_in_dirs("../secret", &search_dirs, None),
            None
        );

        fs::write(&cfg_path, "theme = ../secret\n").unwrap();
        let (_, src_fb, fb_p, _) = resolve_ghostty_palette_from_config(
            &cfg_path,
            &dank_path,
            &search_dirs,
            None,
            Some(ThemeMode::Dark),
        )
        .expect("fallback dankcolors");
        assert_eq!(src_fb, dank_path);
        assert_eq!(fb_p.surface, RgbColor::from_hex("#101010").unwrap());

        fs::write(&cfg_path, "background = #1a1b26\nforeground = #c0caf5\n").unwrap();
        let (_, src_partial, partial_p, partial_ansi) = resolve_ghostty_palette_from_config(
            &cfg_path,
            &dank_path,
            &search_dirs,
            None,
            Some(ThemeMode::Dark),
        )
        .expect("partial ghostty config");
        assert_eq!(src_partial, cfg_path);
        assert_eq!(partial_p.surface, RgbColor::from_hex("#1a1b26").unwrap());
        assert_eq!(partial_p.on_surface, RgbColor::from_hex("#c0caf5").unwrap());
        assert_eq!(partial_ansi, [None; 8]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dms_input_from_osc_matches_enrich_and_rejects_mismatched_themes() {
        let real_dms = parse_dms_colors_json(
            r##"{
  "mode": "dark",
  "colors": {
    "dark": {
      "surface": "#0c0e12",
      "surface_container_low": "#111317",
      "surface_container": "#181a1e",
      "surface_container_high": "#1d2025",
      "surface_container_highest": "#23262b",
      "on_surface": "#f8f7fd",
      "on_surface_variant": "#adadb3",
      "outline": "#7b7c81",
      "outline_variant": "#525358",
      "primary": "#98bcfc",
      "secondary": "#bacff9",
      "tertiary": "#dcc9ff",
      "error": "#ff716c"
    },
    "light": {
      "surface": "#f6f6fb",
      "surface_container_low": "#f0f0f6",
      "surface_container": "#e7e8ee",
      "surface_container_high": "#e1e2e9",
      "surface_container_highest": "#dcdce4",
      "on_surface": "#2a2b30",
      "on_surface_variant": "#535459",
      "outline": "#6f7075",
      "outline_variant": "#9d9da2",
      "primary": "#2e558d",
      "secondary": "#405579",
      "tertiary": "#5e4b83",
      "error": "#a9121f"
    }
  },
  "dank16": {
    "color0": {"dark": "#0c0e12", "light": "#f6f6fb"},
    "color1": {"dark": "#ff729a", "light": "#851938"},
    "color2": {"dark": "#7efc90", "light": "#0d691a"},
    "color3": {"dark": "#fff872", "light": "#736f00"},
    "color4": {"dark": "#7da6ef", "light": "#2b5694"},
    "color5": {"dark": "#7da1df", "light": "#486ea7"},
    "color6": {"dark": "#98bcfc", "light": "#2e558d"},
    "color7": {"dark": "#eff5ff", "light": "#2a2b30"}
  }
}"##,
            None,
        )
        .unwrap();

        let matching_osc = TerminalOscPalette {
            foreground: RgbColor::from_hex("#f8f7fd").unwrap(),
            background: RgbColor::from_hex("#0c0e12").unwrap(),
            ansi: [
                Some(RgbColor::from_hex("#0c0e12").unwrap()),
                Some(RgbColor::from_hex("#ff729a").unwrap()),
                Some(RgbColor::from_hex("#7efc90").unwrap()),
                Some(RgbColor::from_hex("#fff872").unwrap()),
                Some(RgbColor::from_hex("#7da6ef").unwrap()),
                Some(RgbColor::from_hex("#7da1df").unwrap()),
                Some(RgbColor::from_hex("#98bcfc").unwrap()),
                Some(RgbColor::from_hex("#eff5ff").unwrap()),
            ],
        };
        let enriched = dms_input_from_osc(&matching_osc, Some(&real_dms));
        assert_eq!(
            enriched.surface_container,
            RgbColor::from_hex("#181a1e").unwrap()
        );
        assert_eq!(
            enriched.surface_container_high,
            RgbColor::from_hex("#1d2025").unwrap()
        );
        assert_eq!(
            enriched.surface_container_highest,
            RgbColor::from_hex("#23262b").unwrap()
        );

        let purple_dms = parse_dms_colors_json(
            &sample_dms_json("dark", "#211f26", "#2b2930", "#1b1820")
                .replace("#101218", "#141218")
                .replace("#7aa2f7", "#d0bcff")
                .replace("#7dcfff", "#d0bcff"),
            None,
        )
        .unwrap();
        let rejected_purple = dms_input_from_osc(&matching_osc, Some(&purple_dms));
        assert_eq!(
            rejected_purple.surface,
            RgbColor::from_hex("#0c0e12").unwrap()
        );
        assert_eq!(
            rejected_purple.primary,
            RgbColor::from_hex("#98bcfc").unwrap()
        );
        assert_ne!(
            rejected_purple.surface_container,
            RgbColor::from_hex("#211f26").unwrap()
        );

        let tokyo_osc = TerminalOscPalette {
            foreground: RgbColor::from_hex("#c0caf5").unwrap(),
            background: RgbColor::from_hex("#0b0c0f").unwrap(),
            ansi: [
                None,
                None,
                None,
                None,
                Some(RgbColor::from_hex("#7aa2f7").unwrap()),
                None,
                Some(RgbColor::from_hex("#7dcfff").unwrap()),
                None,
            ],
        };
        assert!(!dms_matches_palette(
            tokyo_osc.background,
            &tokyo_osc.ansi,
            &real_dms
        ));
        let tokyo_p = dms_input_from_osc(&tokyo_osc, Some(&real_dms));
        assert_eq!(tokyo_p.primary, RgbColor::from_hex("#7dcfff").unwrap());
        assert_ne!(
            tokyo_p.surface_container,
            RgbColor::from_hex("#181a1e").unwrap()
        );

        let light_dms = parse_dms_colors_json(
            r##"{
  "mode": "dark",
  "colors": {
    "dark": {
      "surface": "#0c0e12",
      "surface_container_low": "#111317",
      "surface_container": "#181a1e",
      "surface_container_high": "#1d2025",
      "surface_container_highest": "#23262b",
      "on_surface": "#f8f7fd",
      "on_surface_variant": "#adadb3",
      "outline": "#7b7c81",
      "outline_variant": "#525358",
      "primary": "#98bcfc",
      "secondary": "#bacff9",
      "tertiary": "#dcc9ff",
      "error": "#ff716c"
    },
    "light": {
      "surface": "#f6f6fb",
      "surface_container_low": "#f0f0f6",
      "surface_container": "#e7e8ee",
      "surface_container_high": "#e1e2e9",
      "surface_container_highest": "#dcdce4",
      "on_surface": "#2a2b30",
      "on_surface_variant": "#535459",
      "outline": "#6f7075",
      "outline_variant": "#9d9da2",
      "primary": "#2e558d",
      "secondary": "#405579",
      "tertiary": "#5e4b83",
      "error": "#a9121f"
    }
  },
  "dank16": {
    "color0": {"dark": "#0c0e12", "light": "#f6f6fb"},
    "color1": {"dark": "#ff729a", "light": "#851938"},
    "color2": {"dark": "#7efc90", "light": "#0d691a"},
    "color3": {"dark": "#fff872", "light": "#736f00"},
    "color4": {"dark": "#7da6ef", "light": "#2b5694"},
    "color5": {"dark": "#7da1df", "light": "#486ea7"},
    "color6": {"dark": "#98bcfc", "light": "#2e558d"},
    "color7": {"dark": "#eff5ff", "light": "#2a2b30"}
  }
}"##,
            Some(ThemeMode::Light),
        )
        .unwrap();
        let light_osc = TerminalOscPalette {
            foreground: RgbColor::from_hex("#2a2b30").unwrap(),
            background: RgbColor::from_hex("#f6f6fb").unwrap(),
            ansi: [
                None,
                None,
                None,
                None,
                Some(RgbColor::from_hex("#2b5694").unwrap()),
                None,
                Some(RgbColor::from_hex("#2e558d").unwrap()),
                None,
            ],
        };
        let light_enriched = dms_input_from_osc(&light_osc, Some(&light_dms));
        assert_eq!(light_enriched.mode, ThemeMode::Light);
        assert_eq!(
            light_enriched.surface_container,
            RgbColor::from_hex("#e7e8ee").unwrap()
        );

        let split_primary_dms =
            parse_dms_colors_json(&sample_dms_json("dark", "#1a1e29", "#232836", "#151821"), None)
                .unwrap();
        let split_primary_osc = TerminalOscPalette {
            foreground: RgbColor::from_hex("#e6eaf2").unwrap(),
            background: RgbColor::from_hex("#101218").unwrap(),
            ansi: [
                None,
                None,
                None,
                None,
                Some(RgbColor::from_hex("#7aa2f7").unwrap()),
                None,
                Some(RgbColor::from_hex("#7dcfff").unwrap()),
                None,
            ],
        };
        assert!(dms_matches_palette(
            split_primary_osc.background,
            &split_primary_osc.ansi,
            &split_primary_dms
        ));
        let kept_primary = dms_input_from_osc(&split_primary_osc, Some(&split_primary_dms));
        assert_eq!(kept_primary.primary, RgbColor::from_hex("#7aa2f7").unwrap());
    }

    #[test]
    fn collect_theme_fingerprint_detects_edits_and_deletions() {
        let dir = std::env::temp_dir().join(format!(
            "agy-theme-fp-all-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let themes = dir.join("ghostty/themes");
        fs::create_dir_all(&themes).unwrap();
        let dms_path = dir.join("dms-colors.json");
        let cfg_path = dir.join("ghostty/config");
        let active_theme = themes.join("dankcolors");
        fs::write(&dms_path, "{}").unwrap();
        fs::write(&cfg_path, "theme = dankcolors\n").unwrap();
        fs::write(&active_theme, "background = #0c0e12\n").unwrap();

        let env = ThemeEnvPaths {
            home: dir.clone(),
            xdg_config: dir.clone(),
            xdg_data: dir.join("share"),
            dms_paths: vec![dms_path.clone()],
            ghostty_config_path: cfg_path.clone(),
            ghostty_dankcolors_path: active_theme.clone(),
        };
        let fp1 = collect_theme_fingerprint(&env).expect("fp1");
        assert_eq!(fp1.len(), 3);

        thread::sleep(Duration::from_millis(20));
        fs::write(&active_theme, "background = #1e1e2e\n").unwrap();
        let fp2 = collect_theme_fingerprint(&env).expect("fp2");
        assert_ne!(fp1, fp2);

        fs::remove_file(&active_theme).unwrap();
        let fp3 = collect_theme_fingerprint(&env).expect("fp3");
        assert_ne!(fp2, fp3);
        assert_eq!(fp3.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mtime_precedence_and_fallback() {
        let dir = std::env::temp_dir().join(format!("agy-dms-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let p_missing = dir.join("missing.json");
        let g_missing = dir.join("dankcolors");
        let fallback = load_live_palette_from_paths(&[p_missing], &g_missing, true);
        assert_eq!(fallback.source, None);
        assert!(fallback.no_bg);
        assert_eq!(fallback.canvas_bg.to_hex(), "#0b0c0f");

        let p_old = dir.join("old.json");
        let p_new = dir.join("new.json");
        fs::write(&p_old, sample_dms_json("dark", "#1a1e29", "#232836", "#151821")).unwrap();
        thread::sleep(Duration::from_millis(50));
        fs::write(&p_new, sample_dms_json("light", "#1a1e29", "#232836", "#151821")).unwrap();

        let loaded = load_live_palette_from_paths(&[p_old, p_new.clone()], &g_missing, false);
        assert_eq!(loaded.mode, ThemeMode::Light);
        assert_eq!(loaded.source, Some(p_new.to_string_lossy().into_owned()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_live_palette_ignores_named_fifo_without_blocking() {
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let dir = std::env::temp_dir().join(format!(
                "agy-theme-fifo-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            let fifo = dir.join("colors.json");
            let c_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
            let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
            assert_eq!(rc, 0);
            let p = load_live_palette_from_paths(std::slice::from_ref(&fifo), &fifo, false);
            assert_eq!(p, default_ghostty_fallback_palette(false));
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn from_hex_rejects_multibyte_utf8_without_panicking() {
        for bad in ["#éa", "éa", "#日本語", "ééé"] {
            assert_eq!(RgbColor::from_hex(bad), None);
        }
        assert_eq!(RgbColor::from_hex("#fff"), Some(RgbColor(255, 255, 255)));
        assert_eq!(RgbColor::from_hex("0af"), Some(RgbColor(0, 170, 255)));
        assert_eq!(
            RgbColor::from_hex("#1a2b3c"),
            Some(RgbColor(0x1a, 0x2b, 0x3c))
        );
        assert_eq!(
            RgbColor::from_hex("1a2b3c"),
            Some(RgbColor(0x1a, 0x2b, 0x3c))
        );
    }
}

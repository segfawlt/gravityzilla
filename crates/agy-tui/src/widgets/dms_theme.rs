use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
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

pub fn parse_ghostty_theme(raw: &str) -> Option<DmsPaletteInput> {
    let mut background: Option<RgbColor> = None;
    let mut foreground: Option<RgbColor> = None;
    let mut palette: [Option<RgbColor>; 8] = [None; 8];

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "background" => {
                background = RgbColor::from_hex(val);
            }
            "foreground" => {
                foreground = RgbColor::from_hex(val);
            }
            "palette" => {
                if let Some((idx_str, hex_str)) = val.split_once('=')
                    && let Ok(idx) = idx_str.trim().parse::<usize>()
                    && idx < 8
                    && let Some(c) = RgbColor::from_hex(hex_str)
                {
                    palette[idx] = Some(c);
                }
            }
            _ => {}
        }
    }

    let bg = background?;
    let fg = foreground?;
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

pub fn default_theme_candidate_paths() -> (Vec<PathBuf>, PathBuf) {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let xdg_cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".cache"));
    let xdg_state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/state"));
    let xdg_config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));

    let mut dms_paths = Vec::new();
    for cand in [
        xdg_cache.join("dms/dms-colors.json"),
        xdg_state.join("dms/dms-colors.json"),
        xdg_cache.join("DankMaterialShell/dms-colors.json"),
        xdg_config.join("DankMaterialShell/dms-colors.json"),
    ] {
        if !dms_paths.contains(&cand) {
            dms_paths.push(cand);
        }
    }
    let ghostty_path = xdg_config.join("ghostty/themes/dankcolors");
    (dms_paths, ghostty_path)
}

pub fn theme_fingerprint_from_paths(
    dms_paths: &[PathBuf],
    ghostty_path: &Path,
) -> Option<(String, u128)> {
    let mut best_dms: Option<(u128, String)> = None;

    for path in dms_paths {
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        let nanos = mtime
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let replace = match &best_dms {
            None => true,
            Some((best_nanos, _)) => nanos > *best_nanos,
        };
        if replace {
            best_dms = Some((nanos, path.to_string_lossy().into_owned()));
        }
    }

    if let Some((nanos, path_str)) = best_dms {
        return Some((path_str, nanos));
    }

    if let Ok(meta) = fs::metadata(ghostty_path)
        && meta.is_file()
        && let Ok(mtime) = meta.modified()
    {
        let nanos = mtime
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        return Some((ghostty_path.to_string_lossy().into_owned(), nanos));
    }

    None
}

pub fn live_theme_fingerprint() -> Option<(String, u128)> {
    let (dms_paths, ghostty_path) = default_theme_candidate_paths();
    theme_fingerprint_from_paths(&dms_paths, &ghostty_path)
}

pub fn load_live_palette_from_paths(
    dms_paths: &[PathBuf],
    ghostty_path: &Path,
    no_bg: bool,
) -> UiPalette {
    let mut best_dms: Option<(SystemTime, PathBuf, DmsPaletteInput)> = None;

    for path in dms_paths {
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        let Some(raw) = read_theme_file_bounded(path) else {
            continue;
        };
        let Some(parsed) = parse_dms_colors_json(&raw, None) else {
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

    if let Some((_, path, parsed)) = best_dms {
        return palette_from_dms(&parsed, Some(path.to_string_lossy().into_owned()), no_bg);
    }

    if let Some(raw) = read_theme_file_bounded(ghostty_path)
        && let Some(parsed) = parse_ghostty_theme(&raw)
    {
        return palette_from_dms(
            &parsed,
            Some(ghostty_path.to_string_lossy().into_owned()),
            no_bg,
        );
    }

    default_ghostty_fallback_palette(no_bg)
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

pub fn load_live_palette() -> UiPalette {
    let no_bg = std::env::var("AGY_NO_BG").is_ok_and(|v| v == "1")
        || std::env::var("TERM").is_ok_and(|v| v == "dumb");
    let (dms_paths, ghostty_path) = default_theme_candidate_paths();
    load_live_palette_from_paths(&dms_paths, &ghostty_path, no_bg)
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

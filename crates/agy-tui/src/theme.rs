use agy_core::dms_theme::{
    RgbColor, UiPalette, default_ghostty_fallback_palette, load_live_palette,
};
use agy_core::types::{QuotaSeverity, ToastSeverity};
use ratatui::style::{Color, Modifier, Style};

pub const CANVAS_BG: Color = Color::Rgb(11, 12, 15);
pub const MODAL_BG: Color = Color::Rgb(15, 17, 23);
pub const SELECTED_BG: Color = Color::Rgb(20, 29, 43);
pub const TOAST_BG: Color = Color::Rgb(20, 29, 43);
pub const RULE_FG: Color = Color::Rgb(36, 41, 54);
pub const ACCENT_LAVENDER: Color = Color::Rgb(183, 148, 244);
pub const ACCENT_BLUE: Color = Color::Rgb(108, 168, 255);
pub const TEXT_PRIMARY: Color = Color::Rgb(226, 232, 240);
pub const TEXT_MUTED: Color = Color::Rgb(124, 133, 152);
pub const ALERT_RED: Color = Color::Rgb(248, 113, 113);
pub const ALERT_AMBER: Color = Color::Rgb(251, 191, 36);
pub const ALERT_GREEN: Color = Color::Rgb(74, 222, 128);

pub fn to_ratatui_color(c: RgbColor) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeStyles {
    pub palette: UiPalette,
}

impl Default for ThemeStyles {
    fn default() -> Self {
        Self::load_live()
    }
}

impl ThemeStyles {
    pub fn load_live() -> Self {
        Self {
            palette: load_live_palette(),
        }
    }

    pub fn from_palette(palette: UiPalette) -> Self {
        Self { palette }
    }

    pub fn canvas_style(&self) -> Style {
        let s = Style::default().fg(to_ratatui_color(self.palette.text_primary));
        if self.palette.no_bg {
            s
        } else {
            s.bg(to_ratatui_color(self.palette.canvas_bg))
        }
    }

    pub fn modal_style(&self) -> Style {
        let s = Style::default().fg(to_ratatui_color(self.palette.text_primary));
        if self.palette.no_bg {
            s
        } else {
            s.bg(to_ratatui_color(self.palette.modal_bg))
        }
    }

    pub fn selected_style(&self) -> Style {
        if self.palette.no_bg {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .bg(to_ratatui_color(self.palette.selected_bg))
                .fg(to_ratatui_color(self.palette.text_primary))
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn user_msg_style(&self) -> Style {
        let s = Style::default().fg(to_ratatui_color(self.palette.text_primary));
        if self.palette.no_bg {
            s.add_modifier(Modifier::BOLD)
        } else {
            s.bg(to_ratatui_color(self.palette.user_msg_bg))
        }
    }

    pub fn card_tint_style(&self, severity: Option<ToastSeverity>) -> Style {
        let base = Style::default().fg(to_ratatui_color(self.palette.text_primary));
        if self.palette.no_bg {
            return base;
        }
        match severity {
            Some(ToastSeverity::Warning | ToastSeverity::ActionRequired) => {
                base.bg(to_ratatui_color(self.palette.tint_warning_bg))
            }
            Some(ToastSeverity::Error) => base.bg(to_ratatui_color(self.palette.tint_error_bg)),
            Some(ToastSeverity::Success) => base.bg(to_ratatui_color(self.palette.tint_success_bg)),
            _ => base.bg(to_ratatui_color(self.palette.canvas_bg)),
        }
    }

    pub fn rule_style(&self, focused: bool) -> Style {
        let fg = if focused {
            self.palette.focus_rule_fg
        } else {
            self.palette.rule_fg
        };
        let s = Style::default().fg(to_ratatui_color(fg));
        if self.palette.no_bg {
            s
        } else {
            s.bg(to_ratatui_color(self.palette.canvas_bg))
        }
    }

    pub fn modal_rule_style(&self) -> Style {
        let s = Style::default().fg(to_ratatui_color(self.palette.rule_fg));
        if self.palette.no_bg {
            s
        } else {
            s.bg(to_ratatui_color(self.palette.modal_bg))
        }
    }

    pub fn muted_style(&self) -> Style {
        Style::default().fg(to_ratatui_color(self.palette.text_muted))
    }

    pub fn faint_style(&self) -> Style {
        Style::default()
            .fg(to_ratatui_color(self.palette.text_faint))
            .add_modifier(Modifier::DIM)
    }

    pub fn repo_header_style(&self) -> Style {
        Style::default()
            .fg(to_ratatui_color(self.palette.accent_secondary))
            .add_modifier(Modifier::BOLD)
    }

    pub fn active_bar_style(&self) -> Style {
        Style::default()
            .fg(to_ratatui_color(self.palette.accent_primary))
            .add_modifier(Modifier::BOLD)
    }

    pub fn heading_style(&self) -> Style {
        Style::default()
            .fg(to_ratatui_color(self.palette.text_primary))
            .add_modifier(Modifier::BOLD)
    }

    pub fn quota_color(&self, severity: QuotaSeverity) -> Color {
        match severity {
            QuotaSeverity::CriticalRed => to_ratatui_color(self.palette.alert_red),
            QuotaSeverity::WarningAmber => to_ratatui_color(self.palette.alert_amber),
            QuotaSeverity::HealthyBlue => to_ratatui_color(self.palette.accent_primary),
        }
    }

    pub fn toast_color(&self, severity: ToastSeverity) -> Color {
        match severity {
            ToastSeverity::Info => to_ratatui_color(self.palette.accent_primary),
            ToastSeverity::Success => to_ratatui_color(self.palette.alert_green),
            ToastSeverity::Warning => to_ratatui_color(self.palette.alert_amber),
            ToastSeverity::ActionRequired => to_ratatui_color(self.palette.accent_secondary),
            ToastSeverity::Error => to_ratatui_color(self.palette.alert_red),
        }
    }
}

fn default_styles() -> ThemeStyles {
    ThemeStyles::from_palette(default_ghostty_fallback_palette(false))
}

pub fn canvas_style() -> Style {
    default_styles().canvas_style()
}

pub fn modal_style() -> Style {
    default_styles().modal_style()
}

pub fn selected_style() -> Style {
    default_styles().selected_style()
}

pub fn rule_style() -> Style {
    default_styles().rule_style(false)
}

pub fn modal_rule_style() -> Style {
    default_styles().modal_rule_style()
}

pub fn muted_style() -> Style {
    default_styles().muted_style()
}

pub fn repo_header_style() -> Style {
    default_styles().repo_header_style()
}

pub fn active_bar_style() -> Style {
    default_styles().active_bar_style()
}

pub fn heading_style() -> Style {
    default_styles().heading_style()
}

pub fn quota_color(severity: QuotaSeverity) -> Color {
    default_styles().quota_color(severity)
}

pub fn toast_color(severity: ToastSeverity) -> Color {
    default_styles().toast_color(severity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_bg_mode_omits_bg_and_uses_reversed_selection() {
        let p = default_ghostty_fallback_palette(true);
        let styles = ThemeStyles::from_palette(p);
        assert_eq!(styles.canvas_style().bg, None);
        assert_eq!(styles.modal_style().bg, None);
        assert_eq!(styles.rule_style(true).bg, None);
        assert!(
            styles
                .selected_style()
                .add_modifier
                .contains(Modifier::REVERSED)
        );
    }
}

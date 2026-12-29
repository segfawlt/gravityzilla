use agy_protocol::session::{PermissionMode, QuotaSeverity, ToastSeverity};
use ratatui::style::{Color, Modifier, Style};

use crate::widgets::dms_theme::{
    RgbColor, UiPalette, default_ghostty_fallback_palette, load_live_palette,
};

pub const CANVAS_BG: Color = Color::Rgb(11, 12, 15);
pub const MODAL_BG: Color = Color::Rgb(15, 17, 23);
pub const SELECTED_BG: Color = Color::Rgb(20, 29, 43);
pub const TOAST_BG: Color = Color::Rgb(24, 34, 52);
pub const BOARD_OPEN_BG: Color = Color::Rgb(20, 41, 31);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticTone {
    HealthyGreen,
    AccentPrimary,
    AccentSecondary,
    WarningAmber,
    CriticalRed,
    NeutralMuted,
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

    pub fn active_card_style(&self) -> Style {
        let s = Style::default().fg(to_ratatui_color(self.palette.text_primary));
        if self.palette.no_bg {
            s.add_modifier(Modifier::BOLD)
        } else {
            s.bg(to_ratatui_color(self.palette.user_msg_bg))
        }
    }

    pub fn open_session_bg(&self) -> Option<Color> {
        if self.palette.no_bg {
            None
        } else {
            Some(to_ratatui_color(
                self.palette.canvas_bg.mix(self.palette.alert_green, 0.14),
            ))
        }
    }

    pub fn board_open_card_style(&self) -> Style {
        let s = Style::default().fg(to_ratatui_color(self.palette.text_primary));
        match self.open_session_bg() {
            Some(bg) => s.bg(bg),
            None => s.add_modifier(Modifier::BOLD),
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

    pub fn border_style(&self, focused: bool, on_modal: bool) -> Style {
        let fg = if focused {
            self.palette.focus_rule_fg
        } else {
            self.palette.rule_fg
        };
        let s = Style::default().fg(to_ratatui_color(fg));
        if self.palette.no_bg {
            s
        } else {
            let bg = if on_modal {
                self.palette.modal_bg
            } else {
                self.palette.canvas_bg
            };
            s.bg(to_ratatui_color(bg))
        }
    }

    pub fn toast_border_style(&self, severity: ToastSeverity) -> Style {
        let s = Style::default().fg(self.toast_color(severity));
        if self.palette.no_bg {
            s.add_modifier(Modifier::REVERSED)
        } else {
            s.bg(to_ratatui_color(self.palette.toast_bg))
        }
    }

    pub fn code_block_style(&self) -> Style {
        let s = Style::default().fg(to_ratatui_color(self.palette.text_primary));
        if self.palette.no_bg {
            s
        } else {
            s.bg(to_ratatui_color(self.palette.modal_bg))
        }
    }

    pub fn inline_code_style(&self) -> Style {
        let s = Style::default().fg(to_ratatui_color(self.palette.accent_primary));
        if self.palette.no_bg {
            s.add_modifier(Modifier::BOLD)
        } else {
            s.bg(to_ratatui_color(self.palette.modal_bg))
        }
    }

    pub fn divider_style(&self, on_modal: bool) -> Style {
        let s = Style::default()
            .fg(to_ratatui_color(self.palette.rule_fg))
            .add_modifier(Modifier::DIM);
        if self.palette.no_bg {
            s
        } else {
            let bg = if on_modal {
                self.palette.modal_bg
            } else {
                self.palette.canvas_bg
            };
            s.bg(to_ratatui_color(bg))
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

    pub fn modal_muted_style(&self) -> Style {
        let s = Style::default().fg(to_ratatui_color(self.palette.text_muted));
        if self.palette.no_bg {
            s
        } else {
            s.bg(to_ratatui_color(self.palette.modal_bg))
        }
    }

    pub fn modal_heading_style(&self) -> Style {
        let s = Style::default()
            .fg(to_ratatui_color(self.palette.text_primary))
            .add_modifier(Modifier::BOLD);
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

    pub fn tone_color(&self, tone: SemanticTone) -> Color {
        let rgb = match tone {
            SemanticTone::HealthyGreen => self.palette.alert_green,
            SemanticTone::AccentPrimary => self.palette.accent_primary,
            SemanticTone::AccentSecondary => self.palette.accent_secondary,
            SemanticTone::WarningAmber => self.palette.alert_amber,
            SemanticTone::CriticalRed => self.palette.alert_red,
            SemanticTone::NeutralMuted => self.palette.text_muted,
        };
        to_ratatui_color(rgb)
    }

    pub fn tone_style(&self, tone: SemanticTone, bold: bool) -> Style {
        let mut s = Style::default().fg(self.tone_color(tone));
        if bold
            || (self.palette.no_bg
                && matches!(tone, SemanticTone::WarningAmber | SemanticTone::CriticalRed))
        {
            s = s.add_modifier(Modifier::BOLD);
        }
        s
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

    pub fn user_bar_style(&self, mode: Option<PermissionMode>, is_recovered: bool) -> Style {
        let fg = if is_recovered {
            self.palette.rule_fg
        } else {
            match mode {
                Some(PermissionMode::Auto) => self.palette.accent_primary,
                Some(PermissionMode::Plan) => self.palette.alert_amber,
                _ => self.palette.accent_secondary,
            }
        };
        let mut style = Style::default()
            .fg(to_ratatui_color(fg))
            .add_modifier(Modifier::BOLD);
        if !self.palette.no_bg {
            style = style.bg(to_ratatui_color(self.palette.user_msg_bg));
        }
        style
    }

    pub fn thought_header_style(&self, is_active_thinking: bool) -> Style {
        if is_active_thinking {
            Style::default()
                .fg(to_ratatui_color(self.palette.alert_amber))
                .add_modifier(Modifier::BOLD)
        } else {
            self.muted_style()
        }
    }

    pub fn quote_bar_style(&self) -> Style {
        Style::default().fg(to_ratatui_color(self.palette.rule_fg))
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
    fn toast_bg_distinct_from_selected_bg() {
        assert_ne!(TOAST_BG, SELECTED_BG);
        assert_eq!(TOAST_BG, Color::Rgb(24, 34, 52));
    }

    #[test]
    fn no_bg_mode_omits_bg_and_uses_reversed_selection() {
        let p = default_ghostty_fallback_palette(true);
        let styles = ThemeStyles::from_palette(p);
        assert_eq!(styles.canvas_style().bg, None);
        assert_eq!(styles.modal_style().bg, None);
        assert_eq!(styles.user_msg_style().bg, None);
        assert_eq!(styles.code_block_style().bg, None);
        assert_eq!(styles.inline_code_style().bg, None);
        assert_eq!(styles.border_style(false, false).bg, None);
        assert_eq!(styles.border_style(true, true).bg, None);
        assert_eq!(styles.toast_border_style(ToastSeverity::Info).bg, None);
        assert_eq!(styles.divider_style(true).bg, None);
        assert_eq!(styles.modal_muted_style().bg, None);
        assert_eq!(styles.modal_heading_style().bg, None);
        assert_eq!(styles.active_card_style().bg, None);
        assert_eq!(styles.rule_style(true).bg, None);
        assert!(
            styles
                .selected_style()
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            styles
                .toast_border_style(ToastSeverity::Warning)
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert!(
            styles
                .inline_code_style()
                .add_modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn dark_palette_sets_distinct_elevated_backgrounds() {
        let p = default_ghostty_fallback_palette(false);
        let styles = ThemeStyles::from_palette(p.clone());
        let canvas = to_ratatui_color(p.canvas_bg);
        let modal = to_ratatui_color(p.modal_bg);
        let user_bg = to_ratatui_color(p.user_msg_bg);
        let selected = to_ratatui_color(p.selected_bg);
        let toast = to_ratatui_color(p.toast_bg);

        assert_eq!(styles.border_style(false, false).bg, Some(canvas));
        assert_eq!(styles.border_style(true, true).bg, Some(modal));
        assert_eq!(
            styles.border_style(true, false).fg,
            Some(to_ratatui_color(p.focus_rule_fg))
        );
        assert_eq!(
            styles.border_style(false, false).fg,
            Some(to_ratatui_color(p.rule_fg))
        );
        assert_eq!(
            styles.toast_border_style(ToastSeverity::Error).bg,
            Some(toast)
        );
        assert_eq!(styles.code_block_style().bg, Some(modal));
        assert_eq!(styles.inline_code_style().bg, Some(modal));
        assert_eq!(styles.divider_style(false).bg, Some(canvas));
        assert_eq!(styles.divider_style(true).bg, Some(modal));
        assert!(styles.divider_style(false).add_modifier.contains(Modifier::DIM));
        assert_eq!(styles.modal_muted_style().bg, Some(modal));
        assert_eq!(styles.modal_heading_style().bg, Some(modal));
        assert_eq!(styles.active_card_style().bg, Some(user_bg));
        assert_eq!(styles.selected_style().bg, Some(selected));
    }

    #[test]
    fn board_open_card_style_distinct_and_respects_no_bg() {
        let dark = ThemeStyles::from_palette(default_ghostty_fallback_palette(false));
        let open_bg = dark.open_session_bg();
        assert!(open_bg.is_some());
        assert_ne!(open_bg, dark.selected_style().bg);
        assert_ne!(open_bg, dark.canvas_style().bg);
        assert_eq!(dark.board_open_card_style().bg, open_bg);

        let no_bg = ThemeStyles::from_palette(default_ghostty_fallback_palette(true));
        assert_eq!(no_bg.open_session_bg(), None);
        assert_eq!(no_bg.board_open_card_style().bg, None);
        assert!(
            no_bg
                .board_open_card_style()
                .add_modifier
                .contains(Modifier::BOLD)
        );
    }
}

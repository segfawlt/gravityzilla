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

pub fn canvas_style() -> Style {
    Style::default().bg(CANVAS_BG).fg(TEXT_PRIMARY)
}

pub fn modal_style() -> Style {
    Style::default().bg(MODAL_BG).fg(TEXT_PRIMARY)
}

pub fn selected_style() -> Style {
    Style::default()
        .bg(SELECTED_BG)
        .fg(TEXT_PRIMARY)
        .add_modifier(Modifier::BOLD)
}

pub fn rule_style() -> Style {
    Style::default().bg(CANVAS_BG).fg(RULE_FG)
}

pub fn modal_rule_style() -> Style {
    Style::default().bg(MODAL_BG).fg(RULE_FG)
}

pub fn muted_style() -> Style {
    Style::default().fg(TEXT_MUTED)
}

pub fn repo_header_style() -> Style {
    Style::default()
        .fg(ACCENT_LAVENDER)
        .add_modifier(Modifier::BOLD)
}

pub fn active_bar_style() -> Style {
    Style::default()
        .fg(ACCENT_BLUE)
        .add_modifier(Modifier::BOLD)
}

pub fn heading_style() -> Style {
    Style::default()
        .fg(TEXT_PRIMARY)
        .add_modifier(Modifier::BOLD)
}

pub fn quota_color(severity: QuotaSeverity) -> Color {
    match severity {
        QuotaSeverity::CriticalRed => ALERT_RED,
        QuotaSeverity::WarningAmber => ALERT_AMBER,
        QuotaSeverity::HealthyBlue => ACCENT_BLUE,
    }
}

pub fn toast_color(severity: ToastSeverity) -> Color {
    match severity {
        ToastSeverity::Info => ACCENT_BLUE,
        ToastSeverity::Success => ALERT_GREEN,
        ToastSeverity::Warning => ALERT_AMBER,
        ToastSeverity::Error => ALERT_RED,
        ToastSeverity::ActionRequired => ACCENT_LAVENDER,
    }
}

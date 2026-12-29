use agy_protocol::session::QuotaSeverity;

pub fn format_quota_reset(
    reset_at_ms: Option<u64>,
    remaining_pct: u8,
    now_ms: u64,
    compact: bool,
) -> String {
    let Some(r) = reset_at_ms else {
        return String::new();
    };
    if remaining_pct >= 100 {
        return String::new();
    }
    if r <= now_ms {
        return "now".into();
    }
    let m = (r - now_ms) / 60_000;
    if m < 60 {
        return format!("{}m", m.max(1));
    }
    let (h, rm) = (m / 60, m % 60);
    if h < 24 {
        return if compact || rm == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{rm}m")
        };
    }
    let (d, rh) = (h / 24, h % 24);
    if compact || rh == 0 {
        format!("{d}d")
    } else {
        format!("{d}d{rh}h")
    }
}

pub fn quota_severity_with(remaining_pct: u8, warn_pct: u8, crit_pct: u8) -> QuotaSeverity {
    if remaining_pct <= crit_pct {
        QuotaSeverity::CriticalRed
    } else if remaining_pct <= warn_pct {
        QuotaSeverity::WarningAmber
    } else {
        QuotaSeverity::HealthyBlue
    }
}

pub fn quota_severity(remaining_pct: u8) -> QuotaSeverity {
    quota_severity_with(remaining_pct, 50, 25)
}

pub fn render_quota_bar_n(remaining_pct: u8, cells: usize) -> String {
    if cells == 0 {
        return "[]".to_string();
    }
    let f = match remaining_pct {
        0 => 0,
        1..=9 => 1.min(cells),
        100..=u8::MAX => cells,
        p => ((usize::from(p) * cells) / 100).clamp(1, cells),
    };
    let mut s = String::from("[");
    for i in 0..cells {
        s.push(if i < f { '█' } else { '░' });
    }
    s.push(']');
    s
}

pub fn render_quota_bar_10(remaining_pct: u8) -> String {
    render_quota_bar_n(remaining_pct, 10)
}

pub fn quota_window_label(window: &str) -> &str {
    let trimmed = window.trim();
    if trimmed.to_ascii_lowercase().contains("5h") {
        "5h"
    } else if trimmed.to_ascii_lowercase().contains("week") || trimmed.eq_ignore_ascii_case("wk") {
        "wk"
    } else {
        trimmed
    }
}

pub fn format_local_hhmm(epoch_ms: u64) -> String {
    #[cfg(unix)]
    {
        let secs = (epoch_ms / 1_000) as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ptr = unsafe { libc::localtime_r(&secs, &mut tm) };
        if !ptr.is_null() {
            return format!(
                "{:02}:{:02}",
                tm.tm_hour.clamp(0, 23),
                tm.tm_min.clamp(0, 59)
            );
        }
    }
    let total_mins = (epoch_ms / 60_000) % (24 * 60);
    format!("{:02}:{:02}", total_mins / 60, total_mins % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_fmt_helpers() {
        assert_eq!(render_quota_bar_10(0), "[░░░░░░░░░░]");
        assert_eq!(render_quota_bar_10(1), "[█░░░░░░░░░]");
        assert_eq!(render_quota_bar_10(100), "[██████████]");
        assert_eq!(quota_severity(25), QuotaSeverity::CriticalRed);
        assert_eq!(quota_severity(50), QuotaSeverity::WarningAmber);
        assert_eq!(quota_severity(51), QuotaSeverity::HealthyBlue);
        assert_eq!(format_quota_reset(Some(500), 50, 1_000, false), "now");
        assert_eq!(format_quota_reset(Some(9_000), 100, 1_000, false), "");
        assert_eq!(
            format_quota_reset(Some(1_000 + 27 * 3_600_000), 50, 1_000, false),
            "1d3h"
        );
        assert_eq!(quota_window_label("5h"), "5h");
        assert_eq!(quota_window_label("weekly"), "wk");
        assert_eq!(quota_window_label("daily"), "daily");

        let clock = format_local_hhmm(1_798_228_105_000);
        assert_eq!(clock.len(), 5);
        assert_eq!(clock.as_bytes()[2], b':');
    }
}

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

pub fn format_local_day_label(epoch_ms: u64, now_ms: u64) -> String {
    if epoch_ms == 0 {
        return "Today".to_string();
    }
    const WDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    #[cfg(unix)]
    {
        let e_secs = (epoch_ms / 1_000) as libc::time_t;
        let n_secs = (now_ms / 1_000) as libc::time_t;
        let mut e_tm: libc::tm = unsafe { std::mem::zeroed() };
        let mut n_tm: libc::tm = unsafe { std::mem::zeroed() };
        let ep = unsafe { libc::localtime_r(&e_secs, &mut e_tm) };
        let np = unsafe { libc::localtime_r(&n_secs, &mut n_tm) };
        if !ep.is_null() && !np.is_null() {
            if e_tm.tm_year == n_tm.tm_year
                && e_tm.tm_mon == n_tm.tm_mon
                && e_tm.tm_mday == n_tm.tm_mday
            {
                return "Today".to_string();
            }
            let wd = WDAYS[usize::try_from(e_tm.tm_wday).unwrap_or(0).min(6)];
            let mo = MONTHS[usize::try_from(e_tm.tm_mon).unwrap_or(0).min(11)];
            return format!("{wd} {} {mo}", e_tm.tm_mday);
        }
    }
    let e_day = epoch_ms / 86_400_000;
    let n_day = now_ms / 86_400_000;
    if e_day == n_day {
        "Today".to_string()
    } else {
        // Fallback civil date from UTC day count (Howard Hinnant's algorithm).
        let z = i64::try_from(e_day).unwrap_or(0) + 719_468;
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let wday = (i64::try_from(e_day).unwrap_or(0) + 4).rem_euclid(7) as usize;
        let mo = MONTHS[usize::try_from(m - 1).unwrap_or(0).min(11)];
        format!("{} {d} {mo}", WDAYS[wday])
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
        assert_eq!(format_local_day_label(0, 1_798_228_105_000), "Today");
        assert_eq!(
            format_local_day_label(1_798_228_105_000, 1_798_228_105_000),
            "Today"
        );
        let earlier = format_local_day_label(1_798_228_105_000 - 3 * 86_400_000, 1_798_228_105_000);
        assert_ne!(earlier, "Today");
        assert_eq!(earlier.split_whitespace().count(), 3);
    }
}

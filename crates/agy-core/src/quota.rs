use crate::types::{QuotaBucket, QuotaGroup, QuotaSeverity, QuotaSnapshot};
use serde::Deserialize;

#[derive(Deserialize)]
struct RawUsage {
    status: String,
    command: Option<RawCmd>,
}
#[derive(Deserialize)]
struct RawCmd {
    data: Option<RawData>,
}
#[derive(Deserialize)]
struct RawData {
    #[serde(default)]
    groups: Vec<RawGroup>,
}
#[derive(Deserialize)]
struct RawGroup {
    name: String,
    #[serde(default)]
    buckets: Vec<RawBucket>,
}
#[derive(Deserialize)]
struct RawBucket {
    id: String,
    window: String,
    remaining_fraction: f64,
    reset_time: Option<String>,
}

fn normalize_group(raw: &str) -> (String, String, String) {
    let l = raw.to_ascii_lowercase();
    if l.contains("gemini") {
        return ("gemini".into(), "Gemini".into(), "Gemini".into());
    }
    if l.contains("claude") || l.contains("gpt") || l.contains("3p") || l.contains("third") {
        return ("claude".into(), "Claude".into(), "Claude".into());
    }
    let key: String = l
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (
        if key.is_empty() { "other".into() } else { key },
        raw.into(),
        raw.chars().take(8).collect(),
    )
}

fn window_rank(w: &str) -> u8 {
    let w = w.to_ascii_lowercase();
    if w.contains("5h") {
        0
    } else if w.contains("week") || w == "wk" {
        1
    } else {
        2
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn parse_reset_time_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        let n = s.parse::<u64>().ok()?;
        return Some(if n < 10_000_000_000 { n * 1000 } else { n });
    }
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    let (yr, mo, dy): (i64, i64, i64) = (
        s.get(0..4)?.parse().ok()?,
        s.get(5..7)?.parse().ok()?,
        s.get(8..10)?.parse().ok()?,
    );
    let (hr, mn, sc): (i64, i64, i64) = (
        s.get(11..13)?.parse().ok()?,
        s.get(14..16)?.parse().ok()?,
        s.get(17..19)?.parse().ok()?,
    );
    if !(1..=12).contains(&mo)
        || !(1..=31).contains(&dy)
        || !(0..=23).contains(&hr)
        || !(0..=59).contains(&mn)
        || !(0..=60).contains(&sc)
    {
        return None;
    }
    let (mut rest, mut ms) = (&s[19..], 0i64);
    if let Some(a) = rest.strip_prefix('.') {
        let len = a.bytes().take_while(|c| c.is_ascii_digit()).count();
        let mut scale = 100i64;
        for ch in a[..len].bytes().take(3) {
            ms += i64::from(ch - b'0') * scale;
            scale /= 10;
        }
        rest = &a[len..];
    }
    let off = if rest == "Z" || rest == "z" {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('+') { 1i64 } else { -1i64 };
        sign * (rest.get(1..3)?.parse::<i64>().ok()? * 3600
            + rest.get(4..6)?.parse::<i64>().ok()? * 60)
    } else {
        return None;
    };
    let secs = days_from_civil(yr, mo, dy) * 86_400 + hr * 3600 + mn * 60 + sc - off;
    u64::try_from(secs.checked_mul(1000)?.checked_add(ms)?).ok()
}

pub fn parse_agy_usage_json(raw: &str, now_ms: u64) -> Option<QuotaSnapshot> {
    let p: RawUsage = serde_json::from_str(raw).ok()?;
    if p.status != "SUCCESS" {
        return None;
    }
    let mut groups: Vec<QuotaGroup> = Vec::new();
    for rg in p.command?.data?.groups {
        if !rg.buckets.iter().all(|b| b.remaining_fraction.is_finite()) {
            continue;
        }
        let (key, name, short_name) = normalize_group(&rg.name);
        let mapped = rg.buckets.into_iter().map(|b| QuotaBucket {
            id: b.id,
            window: b.window,
            remaining_pct: (b.remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as u8,
            reset_at_ms: b.reset_time.as_deref().and_then(parse_reset_time_ms),
        });
        if let Some(g) = groups.iter_mut().find(|g| g.key == key) {
            g.buckets.extend(mapped);
        } else {
            groups.push(QuotaGroup {
                key,
                name,
                short_name,
                buckets: mapped.collect(),
            });
        }
    }
    if groups.is_empty() {
        return None;
    }
    for g in &mut groups {
        g.buckets.sort_by(|a, b| {
            window_rank(&a.window)
                .cmp(&window_rank(&b.window))
                .then_with(|| a.id.cmp(&b.id))
        });
    }
    Some(QuotaSnapshot {
        groups,
        fetched_at_ms: now_ms,
    })
}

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

pub fn quota_severity(remaining_pct: u8) -> QuotaSeverity {
    match remaining_pct {
        0..=25 => QuotaSeverity::CriticalRed,
        26..=50 => QuotaSeverity::WarningAmber,
        _ => QuotaSeverity::HealthyBlue,
    }
}

pub fn render_quota_bar_10(remaining_pct: u8) -> String {
    let f = match remaining_pct {
        0 => 0,
        1..=9 => 1,
        100..=u8::MAX => 10,
        p => usize::from(p / 10),
    };
    let mut s = String::from("[");
    for i in 0..10 {
        s.push(if i < f { '█' } else { '░' });
    }
    s.push(']');
    s
}

pub fn primary_remaining_pct(quota: &QuotaSnapshot, group_key: &str) -> Option<(u8, Option<u64>)> {
    let target = group_key.trim().to_ascii_lowercase();
    let g = quota.groups.iter().find(|g| g.key.to_ascii_lowercase() == target)?;
    let b = g.buckets.iter().min_by(|a, b| {
        a.remaining_pct
            .cmp(&b.remaining_pct)
            .then_with(|| window_rank(&a.window).cmp(&window_rank(&b.window)))
    })?;
    Some((b.remaining_pct, b.reset_at_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_bar_and_reset() {
        let raw = r#"{"status":"SUCCESS","command":{"data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"wk","window":"weekly","remaining_fraction":0.16,"reset_time":"2026-12-27T10:15:00Z"},{"id":"h5","window":"5h","remaining_fraction":0.8,"reset_time":"1798000000"}]}]}}}"#;
        let s = parse_agy_usage_json(raw, 1_000).unwrap();
        assert_eq!(s.groups[0].key, "gemini");
        assert_eq!(s.groups[0].buckets[0].window, "5h");
        assert_eq!(primary_remaining_pct(&s, "gemini").unwrap().0, 16);
        assert_eq!(render_quota_bar_10(0), "[░░░░░░░░░░]");
        assert_eq!(render_quota_bar_10(1), "[█░░░░░░░░░]");
        assert_eq!(render_quota_bar_10(100), "[██████████]");
        assert_eq!(quota_severity(25), QuotaSeverity::CriticalRed);
        assert_eq!(quota_severity(50), QuotaSeverity::WarningAmber);
        assert_eq!(quota_severity(51), QuotaSeverity::HealthyBlue);
        assert_eq!(format_quota_reset(Some(500), 50, 1_000, false), "now");
        assert_eq!(format_quota_reset(Some(9_000), 100, 1_000, false), "");
        assert_eq!(format_quota_reset(Some(1_000 + 27 * 3_600_000), 50, 1_000, false), "1d3h");
    }
}

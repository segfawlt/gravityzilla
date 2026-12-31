use agy_protocol::session::{QuotaBucket, QuotaGroup, QuotaSeverity, QuotaSnapshot};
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
    #[serde(default)]
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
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
        let (key, name, short_name) = normalize_group(&rg.name);
        let mapped: Vec<QuotaBucket> = rg
            .buckets
            .into_iter()
            .filter_map(|b| {
                if b.disabled {
                    return Some(QuotaBucket {
                        id: b.id,
                        window: b.window,
                        remaining_pct: 0,
                        reset_at_ms: None,
                        disabled: true,
                    });
                }
                let frac = b.remaining_fraction.filter(|f| f.is_finite())?;
                Some(QuotaBucket {
                    id: b.id,
                    window: b.window,
                    remaining_pct: (frac.clamp(0.0, 1.0) * 100.0).round() as u8,
                    reset_at_ms: b.reset_time.as_deref().and_then(parse_reset_time_ms),
                    disabled: false,
                })
            })
            .collect();
        if mapped.is_empty() {
            continue;
        }
        if let Some(g) = groups.iter_mut().find(|g| g.key == key) {
            g.buckets.extend(mapped);
        } else {
            groups.push(QuotaGroup {
                key,
                name,
                short_name,
                buckets: mapped,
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

pub fn looks_like_quota_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("context length")
        || lower.contains("context window")
        || lower.contains("max_token_budget")
        || lower.contains("attachments exceed")
    {
        return false;
    }
    [
        "resource_exhausted",
        "quota",
        "rate limit",
        "rate_limit",
        "ratelimit",
        "too many requests",
        "429",
        "usage limit",
        "limit reached",
        "credits exhausted",
        "exhausted capacity",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn quota_exhausted_reset_detail(
    quota: &QuotaSnapshot,
    group_key: &str,
    err_looks_like_quota: bool,
    now_ms: u64,
    buffer_ms: u64,
    stale_fallback_ms: u64,
) -> Option<(u64, bool)> {
    let target = group_key.trim().to_ascii_lowercase();
    let g = quota
        .groups
        .iter()
        .find(|g| g.key.to_ascii_lowercase() == target)?;
    let any_strict_zero = g
        .buckets
        .iter()
        .any(|b| !b.disabled && b.remaining_pct == 0);
    let mut blocked = false;
    let mut max_reset: Option<u64> = None;
    for b in g.buckets.iter().filter(|b| !b.disabled) {
        let is_blocking = if any_strict_zero {
            b.remaining_pct == 0
        } else {
            err_looks_like_quota
                && b.remaining_pct <= 1
                && b.reset_at_ms.is_some_and(|r| r > now_ms)
        };
        if !is_blocking {
            continue;
        }
        blocked = true;
        if let Some(r) = b.reset_at_ms {
            max_reset = Some(max_reset.map_or(r, |cur| cur.max(r)));
        }
    }
    if !blocked {
        return None;
    }
    Some(match max_reset {
        Some(r) if r > now_ms => (r.saturating_add(buffer_ms), true),
        _ => (now_ms.saturating_add(stale_fallback_ms), false),
    })
}

pub fn quota_exhausted_reset_at_ms(
    quota: &QuotaSnapshot,
    group_key: &str,
    err_looks_like_quota: bool,
    now_ms: u64,
    buffer_ms: u64,
    stale_fallback_ms: u64,
) -> Option<u64> {
    quota_exhausted_reset_detail(
        quota,
        group_key,
        err_looks_like_quota,
        now_ms,
        buffer_ms,
        stale_fallback_ms,
    )
    .map(|(ms, _)| ms)
}

pub fn quota_group_restored(quota: &QuotaSnapshot, group_key: &str, min_pct: u8) -> bool {
    let target = group_key.trim().to_ascii_lowercase();
    let Some(g) = quota
        .groups
        .iter()
        .find(|g| g.key.to_ascii_lowercase() == target)
    else {
        return false;
    };
    let mut saw_active = false;
    for b in g.buckets.iter().filter(|b| !b.disabled) {
        saw_active = true;
        if b.remaining_pct < min_pct {
            return false;
        }
    }
    saw_active
}

pub fn primary_remaining_pct(quota: &QuotaSnapshot, group_key: &str) -> Option<(u8, Option<u64>)> {
    let target = group_key.trim().to_ascii_lowercase();
    let g = quota.groups.iter().find(|g| g.key.to_ascii_lowercase() == target)?;
    let b = g.buckets.iter().filter(|b| !b.disabled).min_by(|a, b| {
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
        assert_eq!(
            format_quota_reset(Some(1_000 + 27 * 3_600_000), 50, 1_000, false),
            "1d3h"
        );
    }

    #[test]
    fn parses_disabled_buckets_without_false_blocking_and_formats_local_clock() {
        let raw = r#"{
            "status":"SUCCESS",
            "command":{"data":{"groups":[
                {"name":"Gemini Models","buckets":[
                    {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.851587176322937,"reset_time":"2026-12-27T04:59:59Z"},
                    {"id":"gemini-5h","window":"5h","remaining_fraction":0.7928107380867004,"reset_time":"2026-12-25T22:29:26Z"}
                ]},
                {"name":"Claude and GPT models","buckets":[
                    {"id":"3p-weekly","window":"weekly","remaining_fraction":0,"reset_time":"2026-12-28T21:41:59Z"},
                    {"id":"3p-5h","window":"5h","disabled":true,"remaining_fraction":1}
                ]}
            ]}}
        }"#;
        let snap = parse_agy_usage_json(raw, 1_798_228_105_000).unwrap();
        let gem = snap.groups.iter().find(|g| g.key == "gemini").unwrap();
        assert_eq!(gem.buckets[0].id, "gemini-5h");
        assert_eq!(gem.buckets[0].remaining_pct, 79);
        assert!(!gem.buckets[0].disabled);
        assert_eq!(gem.buckets[1].id, "gemini-weekly");
        assert_eq!(gem.buckets[1].remaining_pct, 85);
        assert!(!gem.buckets[1].disabled);
        assert_eq!(primary_remaining_pct(&snap, "gemini").unwrap().0, 79);

        let cla = snap.groups.iter().find(|g| g.key == "claude").unwrap();
        assert_eq!(cla.buckets[0].id, "3p-5h");
        assert!(cla.buckets[0].disabled);
        assert_eq!(cla.buckets[0].remaining_pct, 0);
        assert_eq!(cla.buckets[0].reset_at_ms, None);
        assert_eq!(cla.buckets[1].id, "3p-weekly");
        assert!(!cla.buckets[1].disabled);
        assert_eq!(cla.buckets[1].remaining_pct, 0);
        assert_eq!(primary_remaining_pct(&snap, "claude").unwrap().0, 0);

        let disabled_zero_raw = r#"{
            "status":"SUCCESS",
            "command":{"data":{"groups":[
                {"name":"Gemini Models","buckets":[
                    {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.8,"reset_time":"2026-12-27T04:59:59Z"},
                    {"id":"gemini-5h","window":"5h","disabled":true,"remaining_fraction":0.0}
                ]}
            ]}}
        }"#;
        let snap2 = parse_agy_usage_json(disabled_zero_raw, 1_000).unwrap();
        assert_eq!(primary_remaining_pct(&snap2, "gemini").unwrap().0, 80);

        assert_eq!(quota_window_label("5h"), "5h");
        assert_eq!(quota_window_label("weekly"), "wk");
        assert_eq!(quota_window_label("daily"), "daily");

        let clock = format_local_hhmm(1_798_228_105_000);
        assert_eq!(clock.len(), 5);
        assert_eq!(clock.as_bytes()[2], b':');
        let hh: u8 = clock[0..2].parse().unwrap();
        let mm: u8 = clock[3..5].parse().unwrap();
        assert!(hh < 24 && mm < 60);
    }

    #[test]
    fn quota_error_and_reset_detection() {
        assert!(looks_like_quota_error("RESOURCE_EXHAUSTED: quota hit"));
        assert!(looks_like_quota_error("HTTP 429 Too Many Requests"));
        assert!(!looks_like_quota_error("context length exceeded"));
        assert!(!looks_like_quota_error("attachments exceed 14MB limit"));

        let now = 1_000_000;
        let snap = QuotaSnapshot {
            fetched_at_ms: now,
            groups: vec![QuotaGroup {
                key: "gemini".into(),
                name: "Gemini".into(),
                short_name: "Gemini".into(),
                buckets: vec![
                    QuotaBucket {
                        id: "gemini-5h".into(),
                        window: "5h".into(),
                        remaining_pct: 0,
                        reset_at_ms: Some(now + 60_000),
                        disabled: false,
                    },
                    QuotaBucket {
                        id: "gemini-weekly".into(),
                        window: "weekly".into(),
                        remaining_pct: 0,
                        reset_at_ms: Some(now + 3_600_000),
                        disabled: false,
                    },
                ],
            }],
        };
        assert_eq!(
            quota_exhausted_reset_at_ms(&snap, "gemini", false, now, 5_000, 30_000),
            Some(now + 3_600_000 + 5_000)
        );
        assert!(!quota_group_restored(&snap, "gemini", 1));

        let single_5h = QuotaSnapshot {
            fetched_at_ms: now,
            groups: vec![QuotaGroup {
                key: "gemini".into(),
                name: "Gemini".into(),
                short_name: "Gemini".into(),
                buckets: vec![
                    QuotaBucket {
                        id: "gemini-5h".into(),
                        window: "5h".into(),
                        remaining_pct: 0,
                        reset_at_ms: Some(now + 60_000),
                        disabled: false,
                    },
                    QuotaBucket {
                        id: "gemini-weekly".into(),
                        window: "weekly".into(),
                        remaining_pct: 0,
                        reset_at_ms: None,
                        disabled: true,
                    },
                ],
            }],
        };
        assert_eq!(
            quota_exhausted_reset_at_ms(&single_5h, "gemini", false, now, 5_000, 30_000),
            Some(now + 65_000)
        );

        let disabled_zero = QuotaSnapshot {
            fetched_at_ms: now,
            groups: vec![QuotaGroup {
                key: "gemini".into(),
                name: "Gemini".into(),
                short_name: "Gemini".into(),
                buckets: vec![
                    QuotaBucket {
                        id: "gemini-5h".into(),
                        window: "5h".into(),
                        remaining_pct: 0,
                        reset_at_ms: None,
                        disabled: true,
                    },
                    QuotaBucket {
                        id: "gemini-weekly".into(),
                        window: "weekly".into(),
                        remaining_pct: 80,
                        reset_at_ms: Some(now + 60_000),
                        disabled: false,
                    },
                ],
            }],
        };
        assert_eq!(
            quota_exhausted_reset_at_ms(&disabled_zero, "gemini", true, now, 5_000, 30_000),
            None
        );
        assert!(quota_group_restored(&disabled_zero, "gemini", 2));

        let rounded_one = QuotaSnapshot {
            fetched_at_ms: now,
            groups: vec![QuotaGroup {
                key: "gemini".into(),
                name: "Gemini".into(),
                short_name: "Gemini".into(),
                buckets: vec![QuotaBucket {
                    id: "gemini-5h".into(),
                    window: "5h".into(),
                    remaining_pct: 1,
                    reset_at_ms: Some(now + 120_000),
                    disabled: false,
                }],
            }],
        };
        assert_eq!(
            quota_exhausted_reset_at_ms(&rounded_one, "gemini", true, now, 5_000, 30_000),
            Some(now + 125_000)
        );
        assert_eq!(
            quota_exhausted_reset_at_ms(&rounded_one, "gemini", false, now, 5_000, 30_000),
            None
        );
        assert!(!quota_group_restored(&rounded_one, "gemini", 2));
        assert!(quota_group_restored(&rounded_one, "gemini", 1));

        let healthy_429 = QuotaSnapshot {
            fetched_at_ms: now,
            groups: vec![QuotaGroup {
                key: "gemini".into(),
                name: "Gemini".into(),
                short_name: "Gemini".into(),
                buckets: vec![QuotaBucket {
                    id: "gemini-5h".into(),
                    window: "5h".into(),
                    remaining_pct: 50,
                    reset_at_ms: Some(now + 120_000),
                    disabled: false,
                }],
            }],
        };
        assert_eq!(
            quota_exhausted_reset_at_ms(&healthy_429, "gemini", true, now, 5_000, 30_000),
            None
        );

        let stale_zero = QuotaSnapshot {
            fetched_at_ms: now,
            groups: vec![QuotaGroup {
                key: "gemini".into(),
                name: "Gemini".into(),
                short_name: "Gemini".into(),
                buckets: vec![QuotaBucket {
                    id: "gemini-5h".into(),
                    window: "5h".into(),
                    remaining_pct: 0,
                    reset_at_ms: Some(now - 1_000),
                    disabled: false,
                }],
            }],
        };
        assert_eq!(
            quota_exhausted_reset_detail(&stale_zero, "gemini", false, now, 5_000, 30_000),
            Some((now + 30_000, false))
        );

        let mixed_zero_and_one = QuotaSnapshot {
            fetched_at_ms: now,
            groups: vec![QuotaGroup {
                key: "gemini".into(),
                name: "Gemini".into(),
                short_name: "Gemini".into(),
                buckets: vec![
                    QuotaBucket {
                        id: "gemini-5h".into(),
                        window: "5h".into(),
                        remaining_pct: 0,
                        reset_at_ms: Some(now + 3_600_000),
                        disabled: false,
                    },
                    QuotaBucket {
                        id: "gemini-weekly".into(),
                        window: "weekly".into(),
                        remaining_pct: 1,
                        reset_at_ms: Some(now + 5 * 86_400_000),
                        disabled: false,
                    },
                ],
            }],
        };
        assert_eq!(
            quota_exhausted_reset_detail(&mixed_zero_and_one, "gemini", true, now, 5_000, 30_000),
            Some((now + 3_600_000 + 5_000, true))
        );
    }
}

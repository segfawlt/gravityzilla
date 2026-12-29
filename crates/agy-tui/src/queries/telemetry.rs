use agy_protocol::config_dto::AutoCompactConfig;
use agy_protocol::session::{MarginSummary, QuotaBucket, QuotaGroup, SessionPhase, SessionSummaryLite};

use crate::theme::SemanticTone;
use crate::widgets::quota_fmt::quota_window_label;

pub const DEFAULT_CTX_WARN_PCT: u8 = 65;
pub const DEFAULT_CTX_CRIT_PCT: u8 = 90;
pub const DEFAULT_QUOTA_WARN_PCT: u8 = 50;
pub const DEFAULT_QUOTA_CRIT_PCT: u8 = 25;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnvThresholdOverrides {
    pub ctx_threshold_tokens: Option<u64>,
    pub ctx_warn_pct: Option<u8>,
    pub ctx_crit_pct: Option<u8>,
    pub quota_warn_pct: Option<u8>,
    pub quota_crit_pct: Option<u8>,
}

fn parse_threshold_tokens(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = if let Some(num) = trimmed
        .strip_suffix('k')
        .or_else(|| trimmed.strip_suffix('K'))
    {
        num.trim().parse::<u64>().ok()?.checked_mul(1_000)?
    } else {
        trimmed.parse::<u64>().ok()?
    };
    (val > 0).then_some(val)
}

fn parse_pct_in(raw: &str, min: u8, max: u8) -> Option<u8> {
    let val = raw.trim().parse::<u8>().ok()?;
    (min..=max).contains(&val).then_some(val)
}

impl EnvThresholdOverrides {
    pub fn from_lookup<F: Fn(&str) -> Option<String>>(lookup: F) -> Self {
        Self {
            ctx_threshold_tokens: lookup("AGY_CTX_THRESHOLD_TOKENS")
                .as_deref()
                .and_then(parse_threshold_tokens),
            ctx_warn_pct: lookup("AGY_CTX_WARN_PCT")
                .as_deref()
                .and_then(|s| parse_pct_in(s, 1, 99)),
            ctx_crit_pct: lookup("AGY_CTX_CRIT_PCT")
                .as_deref()
                .and_then(|s| parse_pct_in(s, 1, 100)),
            quota_warn_pct: lookup("AGY_QUOTA_WARN_PCT")
                .as_deref()
                .and_then(|s| parse_pct_in(s, 1, 99)),
            quota_crit_pct: lookup("AGY_QUOTA_CRIT_PCT")
                .as_deref()
                .and_then(|s| parse_pct_in(s, 0, 99)),
        }
    }

    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryThresholds {
    pub ctx_threshold_override: Option<u64>,
    pub ctx_warn_pct: u8,
    pub ctx_crit_pct: u8,
    pub quota_warn_pct: u8,
    pub quota_crit_pct: u8,
}

impl TelemetryThresholds {
    pub fn resolve(auto_compact: &AutoCompactConfig, env: &EnvThresholdOverrides) -> Self {
        let ctx_warn_pct = env
            .ctx_warn_pct
            .or(auto_compact.warn_pct)
            .unwrap_or(DEFAULT_CTX_WARN_PCT)
            .clamp(1, 99);
        let ctx_crit_min = ctx_warn_pct.saturating_add(1).min(100);
        let ctx_crit_pct = env
            .ctx_crit_pct
            .or(auto_compact.crit_pct)
            .unwrap_or(DEFAULT_CTX_CRIT_PCT)
            .clamp(ctx_crit_min, 100);
        let quota_warn_pct = env
            .quota_warn_pct
            .unwrap_or(DEFAULT_QUOTA_WARN_PCT)
            .clamp(1, 99);
        let quota_crit_max = quota_warn_pct.saturating_sub(1);
        let quota_crit_pct = env
            .quota_crit_pct
            .unwrap_or(DEFAULT_QUOTA_CRIT_PCT)
            .min(quota_crit_max);
        Self {
            ctx_threshold_override: env.ctx_threshold_tokens.filter(|&t| t > 0),
            ctx_warn_pct,
            ctx_crit_pct,
            quota_warn_pct,
            quota_crit_pct,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextTelemetry {
    pub used_tokens: u64,
    pub denom_tokens: u64,
    pub used_k: u64,
    pub denom_k: u64,
    pub pct: u8,
    pub tone: SemanticTone,
    pub is_compact_target: bool,
    pub post_compact_stale: bool,
}

pub fn context_telemetry(
    summary: &SessionSummaryLite,
    auto_compact: &AutoCompactConfig,
    env: &EnvThresholdOverrides,
) -> ContextTelemetry {
    let thresholds = TelemetryThresholds::resolve(auto_compact, env);
    let (denom_tokens, is_compact_target) = if let Some(t) = thresholds.ctx_threshold_override {
        (t, true)
    } else if auto_compact.enabled && auto_compact.threshold_tokens > 0 {
        (auto_compact.threshold_tokens, true)
    } else {
        (summary.max_context_tokens, false)
    };
    let used_tokens = summary.context_tokens;
    let used_k = used_tokens / 1_000;
    let denom_k = denom_tokens / 1_000;
    let (pct, tone) = if denom_tokens == 0 {
        (0, SemanticTone::NeutralMuted)
    } else {
        let pct = ((used_tokens as u128 * 100) / denom_tokens as u128).min(100) as u8;
        let tone = if pct >= thresholds.ctx_crit_pct {
            SemanticTone::CriticalRed
        } else if pct >= thresholds.ctx_warn_pct || summary.post_compact_stale {
            SemanticTone::WarningAmber
        } else {
            SemanticTone::HealthyGreen
        };
        (pct, tone)
    };
    ContextTelemetry {
        used_tokens,
        denom_tokens,
        used_k,
        denom_k,
        pct,
        tone,
        is_compact_target,
        post_compact_stale: summary.post_compact_stale,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthTelemetry {
    pub diag_ok: bool,
    pub diag_errors: u32,
    pub diag_tone: SemanticTone,
    pub watch_ok: bool,
    pub watch_alert: Option<String>,
    pub watch_tone: SemanticTone,
    pub pw_on: bool,
    pub steps_done: u16,
    pub steps_total: u16,
    pub steps_tone: SemanticTone,
}

pub fn health_telemetry(
    summary: Option<&SessionSummaryLite>,
    detail_margin: Option<&MarginSummary>,
) -> HealthTelemetry {
    let Some(s) = summary else {
        return HealthTelemetry {
            diag_ok: true,
            diag_errors: 0,
            diag_tone: SemanticTone::NeutralMuted,
            watch_ok: true,
            watch_alert: None,
            watch_tone: SemanticTone::NeutralMuted,
            pw_on: false,
            steps_done: 0,
            steps_total: 0,
            steps_tone: SemanticTone::NeutralMuted,
        };
    };
    let (diag_ok, diag_errors, watch_ok, watch_alert, pw_on, steps_done, steps_total) =
        if let Some(m) = detail_margin {
            let item_errors = u32::try_from(m.diag_items.len()).unwrap_or(u32::MAX);
            let diag_errors = m.diag_errors.max(item_errors);
            let diag_ok = m.diag_ok && m.diag_errors == 0 && m.diag_items.is_empty();
            let steps_total = u16::try_from(m.steps.len()).unwrap_or(u16::MAX);
            let steps_done = u16::try_from(
                m.steps
                    .iter()
                    .filter(|st| {
                        st.status.eq_ignore_ascii_case("done")
                            || st.status.eq_ignore_ascii_case("completed")
                    })
                    .count(),
            )
            .unwrap_or(u16::MAX);
            (
                diag_ok,
                diag_errors,
                m.watchdog_ok,
                m.watchdog_alert.clone(),
                m.playwright_enabled,
                steps_done,
                steps_total,
            )
        } else {
            let mp = &s.margin_preview;
            (
                mp.diag_ok && mp.diag_errors == 0,
                mp.diag_errors,
                mp.watchdog_ok,
                None,
                false,
                mp.steps_done,
                mp.steps_total,
            )
        };
    let diag_tone = if diag_ok {
        SemanticTone::HealthyGreen
    } else {
        SemanticTone::CriticalRed
    };
    let watch_tone = if watch_ok {
        SemanticTone::HealthyGreen
    } else {
        SemanticTone::WarningAmber
    };
    let steps_tone = if steps_total == 0 {
        SemanticTone::NeutralMuted
    } else if steps_done >= steps_total {
        SemanticTone::HealthyGreen
    } else {
        SemanticTone::AccentPrimary
    };
    HealthTelemetry {
        diag_ok,
        diag_errors,
        diag_tone,
        watch_ok,
        watch_alert,
        watch_tone,
        pw_on,
        steps_done,
        steps_total,
        steps_tone,
    }
}

pub fn select_weekly_bucket(group: &QuotaGroup) -> Option<&QuotaBucket> {
    group
        .buckets
        .iter()
        .find(|b| quota_window_label(&b.window) == "wk")
}

pub fn session_phase_tone(phase: SessionPhase, unread_done: bool) -> SemanticTone {
    match phase {
        SessionPhase::Working => SemanticTone::AccentPrimary,
        SessionPhase::WaitingInput => SemanticTone::WarningAmber,
        SessionPhase::Failed | SessionPhase::Aborted => SemanticTone::CriticalRed,
        SessionPhase::Idle if unread_done => SemanticTone::HealthyGreen,
        SessionPhase::Idle => SemanticTone::NeutralMuted,
    }
}

pub fn outcome_tone(kind: Option<&str>, mark: Option<&str>) -> SemanticTone {
    let k = kind.map(|s| s.trim().to_ascii_lowercase());
    match k.as_deref() {
        Some("clear" | "done" | "ok" | "pass" | "success") => return SemanticTone::HealthyGreen,
        Some("fail" | "error" | "blocked") => return SemanticTone::CriticalRed,
        Some("warn" | "pause" | "partial" | "caveats" | "needs_input") => {
            return SemanticTone::WarningAmber;
        }
        Some("next_step") => return SemanticTone::AccentSecondary,
        _ => {}
    }
    match mark.map(str::trim) {
        Some("✓") => SemanticTone::HealthyGreen,
        Some("✗") => SemanticTone::CriticalRed,
        Some("!" | "?") => SemanticTone::WarningAmber,
        _ => SemanticTone::AccentSecondary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::{MarginPreview, PlanStep};
    use std::collections::BTreeMap;

    #[test]
    fn env_threshold_overrides_parses_k_suffix_and_rejects_invalid() {
        let mut vars = BTreeMap::new();
        vars.insert("AGY_CTX_THRESHOLD_TOKENS", "250k");
        vars.insert("AGY_CTX_WARN_PCT", "70");
        vars.insert("AGY_CTX_CRIT_PCT", "95");
        vars.insert("AGY_QUOTA_WARN_PCT", "40");
        vars.insert("AGY_QUOTA_CRIT_PCT", "10");
        let parsed = EnvThresholdOverrides::from_lookup(|k| vars.get(k).map(|v| v.to_string()));
        assert_eq!(parsed.ctx_threshold_tokens, Some(250_000));
        assert_eq!(parsed.ctx_warn_pct, Some(70));
        assert_eq!(parsed.ctx_crit_pct, Some(95));
        assert_eq!(parsed.quota_warn_pct, Some(40));
        assert_eq!(parsed.quota_crit_pct, Some(10));

        let mut upper = BTreeMap::new();
        upper.insert("AGY_CTX_THRESHOLD_TOKENS", " 120K ");
        let parsed_upper =
            EnvThresholdOverrides::from_lookup(|k| upper.get(k).map(|v| v.to_string()));
        assert_eq!(parsed_upper.ctx_threshold_tokens, Some(120_000));

        let mut invalid = BTreeMap::new();
        invalid.insert("AGY_CTX_THRESHOLD_TOKENS", "0");
        invalid.insert("AGY_CTX_WARN_PCT", "100");
        invalid.insert("AGY_CTX_CRIT_PCT", "0");
        invalid.insert("AGY_QUOTA_WARN_PCT", "0");
        invalid.insert("AGY_QUOTA_CRIT_PCT", "100");
        let parsed_invalid =
            EnvThresholdOverrides::from_lookup(|k| invalid.get(k).map(|v| v.to_string()));
        assert_eq!(parsed_invalid, EnvThresholdOverrides::default());

        let mut bad_str = BTreeMap::new();
        bad_str.insert("AGY_CTX_THRESHOLD_TOKENS", "not-a-number");
        let parsed_bad =
            EnvThresholdOverrides::from_lookup(|k| bad_str.get(k).map(|v| v.to_string()));
        assert_eq!(parsed_bad.ctx_threshold_tokens, None);
    }

    #[test]
    fn telemetry_thresholds_enforces_precedence_and_clamps_inverted_pairs() {
        let cfg = AutoCompactConfig {
            enabled: true,
            threshold_tokens: 300_000,
            warn_pct: Some(75),
            crit_pct: Some(85),
            extra: BTreeMap::new(),
        };
        let env = EnvThresholdOverrides {
            ctx_threshold_tokens: Some(250_000),
            ctx_warn_pct: Some(80),
            ctx_crit_pct: Some(50),
            quota_warn_pct: Some(20),
            quota_crit_pct: Some(40),
        };
        let resolved = TelemetryThresholds::resolve(&cfg, &env);
        assert_eq!(resolved.ctx_threshold_override, Some(250_000));
        assert_eq!(resolved.ctx_warn_pct, 80);
        assert_eq!(resolved.ctx_crit_pct, 81);
        assert_eq!(resolved.quota_warn_pct, 20);
        assert_eq!(resolved.quota_crit_pct, 19);

        let fallback = TelemetryThresholds::resolve(&cfg, &EnvThresholdOverrides::default());
        assert_eq!(fallback.ctx_threshold_override, None);
        assert_eq!(fallback.ctx_warn_pct, 75);
        assert_eq!(fallback.ctx_crit_pct, 85);
        assert_eq!(fallback.quota_warn_pct, DEFAULT_QUOTA_WARN_PCT);
        assert_eq!(fallback.quota_crit_pct, DEFAULT_QUOTA_CRIT_PCT);
    }

    #[test]
    fn context_telemetry_handles_denominator_precedence_and_tones() {
        let mut s = SessionSummaryLite {
            context_tokens: 150_000,
            max_context_tokens: 1_000_000,
            ..Default::default()
        };
        let cfg = AutoCompactConfig {
            enabled: true,
            threshold_tokens: 300_000,
            ..Default::default()
        };
        let t = context_telemetry(&s, &cfg, &EnvThresholdOverrides::default());
        assert_eq!(t.denom_tokens, 300_000);
        assert!(t.is_compact_target);
        assert_eq!(t.pct, 50);
        assert_eq!(t.used_k, 150);
        assert_eq!(t.denom_k, 300);
        assert_eq!(t.tone, SemanticTone::HealthyGreen);

        s.post_compact_stale = true;
        assert_eq!(
            context_telemetry(&s, &cfg, &EnvThresholdOverrides::default()).tone,
            SemanticTone::WarningAmber
        );
        s.post_compact_stale = false;

        s.context_tokens = 280_000;
        assert_eq!(
            context_telemetry(&s, &cfg, &EnvThresholdOverrides::default()).tone,
            SemanticTone::CriticalRed
        );

        let disabled_cfg = AutoCompactConfig {
            enabled: false,
            threshold_tokens: 300_000,
            ..Default::default()
        };
        let max_t = context_telemetry(&s, &disabled_cfg, &EnvThresholdOverrides::default());
        assert_eq!(max_t.denom_tokens, 1_000_000);
        assert!(!max_t.is_compact_target);
        assert_eq!(max_t.pct, 28);

        let zero_s = SessionSummaryLite::default();
        let zero_t = context_telemetry(&zero_s, &disabled_cfg, &EnvThresholdOverrides::default());
        assert_eq!(zero_t.pct, 0);
        assert_eq!(zero_t.tone, SemanticTone::NeutralMuted);
    }

    #[test]
    fn health_telemetry_handles_diag_ok_false_with_zero_errors() {
        let none_h = health_telemetry(None, None);
        assert!(none_h.diag_ok);
        assert_eq!(none_h.diag_tone, SemanticTone::NeutralMuted);
        assert_eq!(none_h.watch_tone, SemanticTone::NeutralMuted);
        assert_eq!(none_h.steps_tone, SemanticTone::NeutralMuted);

        let summary = SessionSummaryLite {
            margin_preview: MarginPreview {
                diag_ok: false,
                diag_errors: 0,
                watchdog_ok: false,
                steps_done: 1,
                steps_total: 3,
                ..Default::default()
            },
            ..Default::default()
        };
        let h_prev = health_telemetry(Some(&summary), None);
        assert!(!h_prev.diag_ok);
        assert_eq!(h_prev.diag_errors, 0);
        assert_eq!(h_prev.diag_tone, SemanticTone::CriticalRed);
        assert!(!h_prev.watch_ok);
        assert_eq!(h_prev.watch_tone, SemanticTone::WarningAmber);
        assert_eq!(h_prev.steps_done, 1);
        assert_eq!(h_prev.steps_total, 3);
        assert_eq!(h_prev.steps_tone, SemanticTone::AccentPrimary);

        let detail = MarginSummary {
            diag_ok: false,
            diag_errors: 0,
            watchdog_ok: true,
            watchdog_alert: None,
            playwright_enabled: true,
            steps: vec![
                PlanStep {
                    text: "a".into(),
                    status: "done".into(),
                },
                PlanStep {
                    text: "b".into(),
                    status: "completed".into(),
                },
            ],
            ..Default::default()
        };
        let h_det = health_telemetry(Some(&summary), Some(&detail));
        assert!(!h_det.diag_ok);
        assert_eq!(h_det.diag_tone, SemanticTone::CriticalRed);
        assert!(h_det.watch_ok);
        assert_eq!(h_det.watch_tone, SemanticTone::HealthyGreen);
        assert!(h_det.pw_on);
        assert_eq!(h_det.steps_done, 2);
        assert_eq!(h_det.steps_total, 2);
        assert_eq!(h_det.steps_tone, SemanticTone::HealthyGreen);
    }

    #[test]
    fn select_weekly_bucket_ignores_5h_and_daily() {
        let group_without_wk = QuotaGroup {
            key: "g1".into(),
            name: "Group 1".into(),
            short_name: "G1".into(),
            buckets: vec![
                QuotaBucket {
                    id: "b1".into(),
                    window: "5h".into(),
                    remaining_pct: 80,
                    reset_at_ms: None,
                    disabled: false,
                },
                QuotaBucket {
                    id: "b2".into(),
                    window: "daily".into(),
                    remaining_pct: 60,
                    reset_at_ms: None,
                    disabled: false,
                },
            ],
        };
        assert_eq!(select_weekly_bucket(&group_without_wk), None);

        let mut group_with_wk = group_without_wk;
        group_with_wk.buckets.push(QuotaBucket {
            id: "b3".into(),
            window: "weekly".into(),
            remaining_pct: 42,
            reset_at_ms: None,
            disabled: false,
        });
        assert_eq!(
            select_weekly_bucket(&group_with_wk).map(|b| b.id.as_str()),
            Some("b3")
        );
    }

    #[test]
    fn phase_and_outcome_tones_map_correctly() {
        assert_eq!(session_phase_tone(SessionPhase::Working, false), SemanticTone::AccentPrimary);
        assert_eq!(session_phase_tone(SessionPhase::WaitingInput, false), SemanticTone::WarningAmber);
        assert_eq!(session_phase_tone(SessionPhase::Failed, false), SemanticTone::CriticalRed);
        assert_eq!(session_phase_tone(SessionPhase::Aborted, false), SemanticTone::CriticalRed);
        assert_eq!(session_phase_tone(SessionPhase::Idle, true), SemanticTone::HealthyGreen);
        assert_eq!(session_phase_tone(SessionPhase::Idle, false), SemanticTone::NeutralMuted);

        assert_eq!(outcome_tone(Some("clear"), None), SemanticTone::HealthyGreen);
        assert_eq!(outcome_tone(Some("done"), None), SemanticTone::HealthyGreen);
        assert_eq!(outcome_tone(Some("blocked"), None), SemanticTone::CriticalRed);
        assert_eq!(outcome_tone(Some("error"), None), SemanticTone::CriticalRed);
        assert_eq!(outcome_tone(Some("caveats"), None), SemanticTone::WarningAmber);
        assert_eq!(outcome_tone(Some("needs_input"), None), SemanticTone::WarningAmber);
        assert_eq!(outcome_tone(Some("needs_input"), Some("?")), SemanticTone::WarningAmber);
        assert_eq!(outcome_tone(Some("warn"), None), SemanticTone::WarningAmber);
        assert_eq!(outcome_tone(Some("next_step"), Some("→")), SemanticTone::AccentSecondary);
        assert_eq!(outcome_tone(None, Some("✓")), SemanticTone::HealthyGreen);
        assert_eq!(outcome_tone(None, Some("✗")), SemanticTone::CriticalRed);
        assert_eq!(outcome_tone(None, Some("!")), SemanticTone::WarningAmber);
        assert_eq!(outcome_tone(None, Some("?")), SemanticTone::WarningAmber);
        assert_eq!(outcome_tone(None, Some("→")), SemanticTone::AccentSecondary);
        assert_eq!(outcome_tone(None, None), SemanticTone::AccentSecondary);
    }
}

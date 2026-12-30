use crate::security::{read_regular_file_nofollow, read_regular_file_tail_nofollow};
pub use agy_protocol::session::{
    BgTaskInfo, CANONICAL_USED_CATEGORIES, DiagAlert, MarginOutcome, MarginPreview, MarginSummary,
    MarginTake, PlanStep, UsedItem,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const BG_TASK_STALE_MS: u64 = 30 * 60 * 1000;
pub const MAX_MARGIN_JSON_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_MARGIN_TRANSCRIPT_TAIL_BYTES: usize = 2 * 1024 * 1024;
const LEGACY_TRANSCRIPT_CATEGORIES: [&str; 3] = ["edits", "search", "mcp"];

pub fn is_valid_cid(cid: &str) -> bool {
    (4..=128).contains(&cid.len())
        && !cid.contains("..")
        && !cid.contains('/')
        && !cid.contains('\\')
        && cid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn find_brain_dir(home: &Path, cid: &str) -> Option<PathBuf> {
    if !is_valid_cid(cid) {
        return None;
    }
    let agy_direct = home.join(".gemini/antigravity/brain").join(cid);
    if agy_direct.is_dir() {
        return Some(agy_direct);
    }
    for e in fs::read_dir(home.join(".gemini")).ok()?.flatten() {
        let p = e.path().join("brain").join(cid);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn resolve_diag_home(home: &Path) -> PathBuf {
    non_empty_env_path("AGY_DIAGNOSTICS_HOME").unwrap_or_else(|| home.join(".agents/diagnostics"))
}

pub fn resolve_watchdog_home(home: &Path) -> PathBuf {
    non_empty_env_path("AGY_WATCHDOG_HOME").unwrap_or_else(|| home.join(".agents/watchdog"))
}

fn pick_existing_path(primary: PathBuf, fallback: PathBuf) -> Option<PathBuf> {
    if fs::symlink_metadata(&primary).is_ok() {
        Some(primary)
    } else if fs::symlink_metadata(&fallback).is_ok() {
        Some(fallback)
    } else {
        None
    }
}

pub fn margin_input_paths_with_homes(
    brain_dir: &Path,
    home: &Path,
    diag_home: &Path,
    watchdog_home: &Path,
    cid: &str,
) -> [Option<PathBuf>; 8] {
    let pstack_home = crate::pstack::resolve_pstack_config_dir(home);
    margin_input_paths_with_pstack_home(
        brain_dir,
        home,
        diag_home,
        watchdog_home,
        &pstack_home,
        cid,
    )
}

pub fn margin_input_paths_with_pstack_home(
    brain_dir: &Path,
    home: &Path,
    diag_home: &Path,
    watchdog_home: &Path,
    pstack_home: &Path,
    cid: &str,
) -> [Option<PathBuf>; 8] {
    let sys_margin = brain_dir.join(".system_generated/margin");
    let intent = pick_existing_path(sys_margin.join("intent.json"), brain_dir.join("intent.json"));
    let topics = pick_existing_path(sys_margin.join("topics.json"), brain_dir.join("topics.json"));
    let outcome = pick_existing_path(
        sys_margin.join("outcome.json"),
        brain_dir.join("outcome.json"),
    );
    let transcript = pick_existing_path(
        brain_dir.join(".system_generated/logs/transcript.jsonl"),
        brain_dir.join("transcript.jsonl"),
    );

    let (diag, watchdog, pstack_cfg) = if is_valid_cid(cid) {
        let diag_p = pick_existing_path(
            diag_home.join("pending").join(format!("{cid}.json")),
            home.join(".gemini/diagnostics/sessions")
                .join(format!("{cid}.json")),
        );
        let wd_p = pick_existing_path(
            watchdog_home.join("sessions").join(format!("{cid}.json")),
            home.join(".gemini/watchdog/sessions")
                .join(format!("{cid}.json")),
        );
        let ps_cfg = {
            let p = pstack_home.join("config.json");
            fs::symlink_metadata(&p).is_ok().then_some(p)
        };
        (diag_p, wd_p, ps_cfg)
    } else {
        (None, None, None)
    };
    let pstack_state = pick_existing_path(
        sys_margin.join("pstack.json"),
        brain_dir.join("pstack.json"),
    );

    [
        intent,
        topics,
        outcome,
        transcript,
        diag,
        watchdog,
        pstack_state,
        pstack_cfg,
    ]
}

pub fn margin_input_paths(brain_dir: &Path, home: &Path, cid: &str) -> [Option<PathBuf>; 8] {
    let diag_home = resolve_diag_home(home);
    let watchdog_home = resolve_watchdog_home(home);
    margin_input_paths_with_homes(brain_dir, home, &diag_home, &watchdog_home, cid)
}

pub fn read_margin_summary(brain_dir: &Path) -> MarginSummary {
    read_full_margin_and_tasks(brain_dir, None, None, 0).0
}

pub fn read_full_margin_and_tasks(
    brain_dir: &Path,
    home: Option<&Path>,
    cid: Option<&str>,
    now_ms: u64,
) -> (MarginSummary, Vec<BgTaskInfo>, Option<bool>) {
    let diag_home = home.map(resolve_diag_home);
    let watchdog_home = home.map(resolve_watchdog_home);
    read_full_margin_and_tasks_with_homes(
        brain_dir,
        home,
        diag_home.as_deref(),
        watchdog_home.as_deref(),
        cid,
        now_ms,
    )
}

pub fn read_full_margin_and_tasks_with_homes(
    brain_dir: &Path,
    home: Option<&Path>,
    diag_home: Option<&Path>,
    watchdog_home: Option<&Path>,
    cid: Option<&str>,
    now_ms: u64,
) -> (MarginSummary, Vec<BgTaskInfo>, Option<bool>) {
    let pstack_home = home.map(crate::pstack::resolve_pstack_config_dir);
    read_full_margin_and_tasks_with_pstack_home(
        brain_dir,
        home,
        diag_home,
        watchdog_home,
        pstack_home.as_deref(),
        cid,
        now_ms,
    )
}

pub fn read_full_margin_and_tasks_with_pstack_home(
    brain_dir: &Path,
    home: Option<&Path>,
    diag_home: Option<&Path>,
    watchdog_home: Option<&Path>,
    pstack_home: Option<&Path>,
    cid: Option<&str>,
    now_ms: u64,
) -> (MarginSummary, Vec<BgTaskInfo>, Option<bool>) {
    let mut m = MarginSummary {
        take_ok: true,
        diag_ok: true,
        watchdog_ok: true,
        ..Default::default()
    };
    let sys_margin = brain_dir.join(".system_generated/margin");
    let brain_roots = [brain_dir.to_path_buf()];

    // Apply legacy fallback first so `.system_generated/margin/*` overrides if both exist.
    let mut latest_user_step: Option<u64> = None;
    let mut pending_outcomes: Vec<Value> = Vec::new();
    for base in [brain_dir, &sys_margin] {
        if let Some(v) = read_json_under(&brain_roots, &base.join("topics.json")) {
            if let Some(step) = v
                .get("askUserStep")
                .or_else(|| v.get("at"))
                .and_then(Value::as_u64)
            {
                latest_user_step = Some(latest_user_step.map_or(step, |cur| cur.max(step)));
            }
            apply_topics(&mut m, &v);
        }
        if let Some(v) = read_json_under(&brain_roots, &base.join("intent.json")) {
            if let Some(step) = v.get("userStep").and_then(Value::as_u64) {
                latest_user_step = Some(latest_user_step.map_or(step, |cur| cur.max(step)));
            }
            apply_intent(&mut m, &v);
        }
        if let Some(v) = read_json_under(&brain_roots, &base.join("outcome.json")) {
            pending_outcomes.push(v);
        }
        if let Some(v) = read_json_under(&brain_roots, &base.join("used.json")) {
            merge_used_object(&mut m, &v);
            merge_used_new_map(&mut m, &v);
        }
        if let Some(v) = read_json_under(&brain_roots, &base.join("pstack.json")) {
            if let Some(mode) = get_str(&v, &["mode"]) {
                m.pstack_mode = Some(mode.to_string());
            }
            if let Some(pb) = get_str(&v, &["playbook"]) {
                m.pstack_playbook = Some(pb.to_string());
            }
        }
    }

    let sys_transcript = brain_dir.join(".system_generated/logs/transcript.jsonl");
    let legacy_transcript = brain_dir.join("transcript.jsonl");
    let transcript_user_step = if fs::symlink_metadata(&sys_transcript).is_ok() {
        scan_transcript_used(&brain_roots, &sys_transcript, &mut m)
    } else if fs::symlink_metadata(&legacy_transcript).is_ok() {
        scan_transcript_used(&brain_roots, &legacy_transcript, &mut m)
    } else {
        None
    };
    if let Some(step) = transcript_user_step {
        latest_user_step = Some(latest_user_step.map_or(step, |cur| cur.max(step)));
    }

    for v in &pending_outcomes {
        apply_outcome(&mut m, v, latest_user_step);
    }

    for (k, c) in m.used_counts.clone() {
        let e = m.used_details.entry(k).or_default();
        e.count = e.count.max(c);
    }

    if let Some(h) = home {
        let home_roots = [h.to_path_buf()];
        m.playwright_enabled = detect_playwright_enabled(&home_roots, h);
        if let Some(id) = cid
            && is_valid_cid(id)
        {
            let pstack_dir = pstack_home
                .map(Path::to_path_buf)
                .unwrap_or_else(|| crate::pstack::resolve_pstack_config_dir(h));
            match crate::pstack::read_session_poteto_mode_at(h, &pstack_dir, id) {
                Some(true) => {
                    m.pstack_mode = Some("session".to_string());
                }
                Some(false) | None if m.pstack_mode.as_deref() == Some("session") => {
                    m.pstack_mode = None;
                    m.pstack_playbook = None;
                }
                _ => {}
            }
        }
    }

    if let Some(id) = cid
        && is_valid_cid(id)
    {
        let mut diag_roots = Vec::new();
        if let Some(dh) = diag_home {
            diag_roots.push(dh.to_path_buf());
        }
        if let Some(h) = home {
            diag_roots.push(h.to_path_buf());
        }
        let primary_diag = diag_home.map(|dh| dh.join("pending").join(format!("{id}.json")));
        let fallback_diag = home.map(|h| {
            h.join(".gemini/diagnostics/sessions")
                .join(format!("{id}.json"))
        });
        let diag_val = primary_diag
            .as_deref()
            .and_then(|p| read_json_under(&diag_roots, p))
            .or_else(|| {
                fallback_diag
                    .as_deref()
                    .and_then(|p| read_json_under(&diag_roots, p))
            });
        if let Some(v) = diag_val {
            apply_session_diagnostics(&mut m, &v);
        }
    }

    let mut fully_idle = None;
    if let Some(id) = cid
        && is_valid_cid(id)
    {
        let mut wd_roots = Vec::new();
        if let Some(wh) = watchdog_home {
            wd_roots.push(wh.to_path_buf());
        }
        if let Some(h) = home {
            wd_roots.push(h.to_path_buf());
        }
        let primary_wd = watchdog_home.map(|wh| wh.join("sessions").join(format!("{id}.json")));
        let fallback_wd = home.map(|h| {
            h.join(".gemini/watchdog/sessions")
                .join(format!("{id}.json"))
        });
        let wd_val = primary_wd
            .as_deref()
            .and_then(|p| read_json_under(&wd_roots, p))
            .or_else(|| {
                fallback_wd
                    .as_deref()
                    .and_then(|p| read_json_under(&wd_roots, p))
            });
        if let Some(v) = wd_val {
            apply_watchdog_state(&mut m, &v, &mut fully_idle);
        }
    }

    let tasks = scan_bg_tasks(
        &brain_roots,
        &brain_dir.join(".system_generated/tasks"),
        fully_idle,
        now_ms,
    );
    (m, tasks, fully_idle)
}

fn read_bounded_under_roots(
    allowed_roots: &[PathBuf],
    path: &Path,
    max_bytes: usize,
) -> Option<String> {
    if allowed_roots.is_empty() {
        return None;
    }
    read_regular_file_nofollow(path, allowed_roots, max_bytes).ok()
}

fn read_json_under(allowed_roots: &[PathBuf], path: &Path) -> Option<Value> {
    let raw = read_bounded_under_roots(allowed_roots, path, MAX_MARGIN_JSON_BYTES)?;
    serde_json::from_str(&raw).ok()
}

fn detect_playwright_enabled(home_roots: &[PathBuf], home: &Path) -> bool {
    if let Some(cfg) = read_json_under(home_roots, &home.join(".gemini/config/config.json"))
        && let Some(en) = cfg
            .get("plugins")
            .and_then(|p| p.get("playwright"))
            .and_then(|e| e.get("enabled"))
            .and_then(Value::as_bool)
    {
        return en;
    }
    let Some(v) = read_json_under(home_roots, &home.join(".gemini/mcp_config.json")) else {
        return false;
    };
    let Some(servers) = v.get("mcpServers").and_then(Value::as_object) else {
        return false;
    };
    for key in ["playwright", "playwright-mcp"] {
        if let Some(entry) = servers.get(key).and_then(Value::as_object) {
            let disabled = entry
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let enabled = entry
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if !disabled && enabled {
                return true;
            }
        }
    }
    false
}

fn apply_watchdog_state(m: &mut MarginSummary, v: &Value, fully_idle: &mut Option<bool>) {
    m.watchdog_enabled = true;
    m.watchdog_status = get_str(v, &["phase", "status"]).map(str::to_string);

    let last_alert_str = match v.get("last_alert") {
        Some(Value::Object(o)) => {
            let detail = o
                .get("detail")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let kind = o
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match (kind, detail) {
                (Some(k), Some(d)) => Some(format!("{k}: {d}")),
                (None, Some(d)) => Some(d.to_string()),
                (Some(k), None) => Some(k.to_string()),
                (None, None) => None,
            }
        }
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    };
    let guidance_alert = v
        .get("pending_guidance")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .find(|s| !s.is_empty())
                .map(str::to_string)
        });

    m.watchdog_alert = last_alert_str
        .or_else(|| get_str(v, &["alert", "reason"]).map(str::to_string))
        .or(guidance_alert);
    m.watchdog_ok = v
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(m.watchdog_alert.is_none());
    *fully_idle = v
        .get("fullyIdle")
        .or_else(|| v.get("fully_idle"))
        .and_then(Value::as_bool)
        .or_else(|| {
            let is_idle_phase = get_str(v, &["phase"]) == Some("idle");
            let no_inflight = v
                .get("inflight_tools")
                .and_then(Value::as_object)
                .is_none_or(|o| o.is_empty());
            (is_idle_phase && no_inflight).then_some(true)
        });
}

fn push_diag_dict_entries(
    obj: &serde_json::Map<String, Value>,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<DiagAlert>,
) {
    for (file_path, info) in obj {
        let trimmed = file_path.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            continue;
        }
        let summary = match info {
            Value::Object(_) => get_str(info, &["summary", "detail", "checker"])
                .unwrap_or("syntax error")
                .to_string(),
            Value::String(s) if !s.trim().is_empty() => s.trim().to_string(),
            _ => "syntax error".to_string(),
        };
        out.push(DiagAlert {
            file: trimmed.to_string(),
            summary,
        });
    }
}

fn apply_session_diagnostics(m: &mut MarginSummary, v: &Value) {
    let has_explicit_outcome_failure = !m.diag_ok && !m.diag_items.is_empty();
    if has_explicit_outcome_failure {
        return;
    }
    if let Some(en) = v
        .get("diag_enabled")
        .or_else(|| v.get("enabled"))
        .or_else(|| v.get("diagnostics").and_then(|d| d.get("enabled")))
        .and_then(Value::as_bool)
    {
        m.diag_enabled = en;
    } else {
        m.diag_enabled = true;
    }

    if m.diag_items.is_empty() {
        let mut collected = Vec::new();
        let mut seen = BTreeSet::new();
        if let Some(obj) = v.get("active_unfixed").and_then(Value::as_object) {
            push_diag_dict_entries(obj, &mut seen, &mut collected);
        }
        if let Some(obj) = v.get("pending_inject").and_then(Value::as_object) {
            push_diag_dict_entries(obj, &mut seen, &mut collected);
        }
        if collected.is_empty()
            && let Some(arr) = v
                .get("diag_items")
                .or_else(|| v.get("items"))
                .or_else(|| v.get("diagnostics").and_then(|d| d.get("items")))
                .and_then(Value::as_array)
        {
            for it in arr {
                if let Some(file) = get_str(it, &["file", "path"]) {
                    collected.push(DiagAlert {
                        file: file.into(),
                        summary: get_str(it, &["summary", "message"]).unwrap_or("").into(),
                    });
                }
            }
        }
        m.diag_items = collected;
    }

    if let Some(errs) = v
        .get("diag_errors")
        .or_else(|| v.get("errors"))
        .and_then(Value::as_u64)
    {
        m.diag_errors = m.diag_errors.max(errs as u32);
    } else if !m.diag_items.is_empty() {
        m.diag_errors = m.diag_errors.max(m.diag_items.len() as u32);
    }
    if let Some(ok) = v
        .get("diag_ok")
        .or_else(|| v.get("ok"))
        .and_then(Value::as_bool)
    {
        m.diag_ok = m.diag_ok && ok;
    } else if m.diag_errors > 0 || !m.diag_items.is_empty() {
        m.diag_ok = false;
    }
}

fn get_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| {
        v.get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })
}

fn apply_intent(m: &mut MarginSummary, v: &Value) {
    if let Some(s) = get_str(v, &["ask", "intent", "prompt"]) {
        m.ask = Some(s.into());
    }
    if let Some(s) = get_str(v, &["wants", "goal"]) {
        m.wants = Some(s.into());
    }
    if let Some(tv) = v.get("take") {
        let take = match tv {
            Value::String(s) if !s.trim().is_empty() => Some(MarginTake {
                stance: "fine".into(),
                label: s.trim().into(),
                why: None,
            }),
            Value::Object(o) => {
                let stance = o
                    .get("stance")
                    .and_then(Value::as_str)
                    .unwrap_or("fine")
                    .trim()
                    .to_ascii_lowercase();
                let label = o
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or(&stance)
                    .trim()
                    .into();
                let why = o
                    .get("why")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(Into::into);
                Some(MarginTake { stance, label, why })
            }
            _ => None,
        };
        if let Some(t) = take {
            m.take_ok = t.stance == "fine";
            m.take_label = Some(t.label.clone());
            m.take = Some(t);
        }
    }
    if let Some(ok) = v.get("take_ok").and_then(Value::as_bool) {
        m.take_ok = ok;
    }
    if let Some(l) = get_str(v, &["take_label", "action"]) {
        m.take_label = Some(l.into());
    }
    if let Some(arr) = v
        .get("steps")
        .or_else(|| v.get("plan"))
        .and_then(Value::as_array)
    {
        m.steps = arr
            .iter()
            .filter_map(|it| {
                let text = get_str(it, &["text", "step", "title"])?.into();
                let status = it
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("pending")
                    .into();
                Some(PlanStep { text, status })
            })
            .collect();
    }
    merge_used_counts(m, v);
    if let Some(d) = v.get("used_details").or_else(|| v.get("used")) {
        merge_used_object(m, d);
    }
    merge_used_new_map(m, v);
}

fn apply_topics(m: &mut MarginSummary, v: &Value) {
    if let Some(s) = get_str(v, &["sess_summary", "summary", "session_summary"]) {
        m.sess_summary = Some(s.into());
    }
    if let Some(s) = get_str(v, &["ask"]) {
        m.ask = Some(s.into());
    }
    if let Some(arr) = v.get("topics").and_then(Value::as_array) {
        m.topics = arr
            .iter()
            .filter_map(|it| match it {
                Value::String(s) if !s.trim().is_empty() => Some(s.trim().into()),
                Value::Object(_) => get_str(it, &["title", "topic"]).map(Into::into),
                _ => None,
            })
            .collect();
    }
    if let Some(explicit) = get_str(v, &["topic", "current", "title"]) {
        m.topic = Some(explicit.into());
    } else if m.topic.is_none() {
        m.topic = m.topics.first().cloned();
    }
}

fn default_mark_for_kind(kind: &str) -> &'static str {
    match kind {
        "clear" | "done" | "ok" => "✓",
        "next_step" => "→",
        "needs_input" => "?",
        "caveats" => "!",
        "blocked" => "✗",
        _ => "",
    }
}

fn apply_outcome(m: &mut MarginSummary, v: &Value, latest_user_step: Option<u64>) {
    let outcome_running = v.get("running").and_then(Value::as_bool) == Some(true);
    let outcome_user_step = v
        .get("userStep")
        .or_else(|| v.get("targetUserStep"))
        .and_then(Value::as_u64);
    let outcome_stale = outcome_running
        || outcome_user_step
            .is_some_and(|os| latest_user_step.is_some_and(|ls| os < ls));

    if outcome_stale {
        // Keep current-turn outcome empty when outcome.json belongs to an older turn or is still running.
    } else if let Some(o) = v.get("outcome").and_then(Value::as_object) {
        let label = o
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let kind = o
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("info")
            .to_string();
        let mark = o
            .get("mark")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_mark_for_kind(&kind))
            .to_string();
        let outcome = MarginOutcome {
            kind,
            mark,
            label: label.clone(),
            summary: o.get("summary").and_then(Value::as_str).map(Into::into),
            has_follow_up_pause: o
                .get("has_follow_up_pause")
                .or_else(|| o.get("hasFollowUpPause"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        if !label.is_empty() {
            m.outcome_label = Some(label);
        }
        m.outcome = Some(outcome);
    } else {
        let flat_kind = get_str(v, &["kind"]).map(str::to_string);
        let flat_label = get_str(v, &["outcome_label", "outcome", "label", "status"])
            .map(str::to_string);
        let flat_summary = get_str(v, &["summary"]).map(str::to_string);
        let flat_mark = get_str(v, &["mark"]).map(str::to_string);

        if let Some(ref l) = flat_label {
            m.outcome_label = Some(l.clone());
        } else if let Some(ref k) = flat_kind {
            m.outcome_label = Some(k.replace('_', " "));
        }

        if flat_kind.is_some() || flat_label.is_some() {
            let kind = flat_kind.unwrap_or_else(|| "done".into());
            let mark = flat_mark.unwrap_or_else(|| {
                let d = default_mark_for_kind(&kind);
                if d.is_empty() {
                    "✓".into()
                } else {
                    d.into()
                }
            });
            let label = flat_label.unwrap_or_else(|| kind.replace('_', " "));
            let has_follow_up_pause = v
                .get("has_follow_up_pause")
                .or_else(|| v.get("hasFollowUpPause"))
                .and_then(Value::as_bool)
                .unwrap_or(matches!(kind.as_str(), "needs_input" | "next_step"));
            m.outcome = Some(MarginOutcome {
                kind,
                mark,
                label,
                summary: flat_summary,
                has_follow_up_pause,
            });
        }
    }

    if let Some(ok) = v.get("diag_ok").and_then(Value::as_bool) {
        m.diag_ok = ok;
    }
    if let Some(arr) = v
        .get("diag_items")
        .or_else(|| v.get("diagnostics").and_then(|d| d.get("items")))
        .and_then(Value::as_array)
    {
        m.diag_items = arr
            .iter()
            .filter_map(|it| {
                Some(DiagAlert {
                    file: get_str(it, &["file", "path"])?.into(),
                    summary: get_str(it, &["summary", "message"]).unwrap_or("").into(),
                })
            })
            .collect();
    }
    if let Some(en) = v
        .get("diag_enabled")
        .or_else(|| v.get("diagnostics").and_then(|d| d.get("enabled")))
        .and_then(Value::as_bool)
    {
        m.diag_enabled = en;
    } else if !m.diag_items.is_empty() {
        m.diag_enabled = true;
    }
    if let Some(errs) = v.get("diag_errors").and_then(Value::as_u64) {
        m.diag_errors = errs as u32;
    } else if !m.diag_items.is_empty() {
        m.diag_errors = m.diag_items.len() as u32;
    }
    if let Some(ok) = v.get("watchdog_ok").and_then(Value::as_bool) {
        m.watchdog_ok = ok;
    }
    if let Some(el) = v
        .get("elapsed_ms")
        .or_else(|| v.get("elapsedMs"))
        .and_then(Value::as_u64)
    {
        m.elapsed_ms = Some(el);
    }
    if let Some(ls) = v
        .get("last_step_at_ms")
        .or_else(|| v.get("lastStepAtMs"))
        .and_then(Value::as_u64)
    {
        m.last_step_at_ms = Some(ls);
    }
    merge_used_counts(m, v);
    if let Some(d) = v.get("used_details").or_else(|| v.get("used")) {
        merge_used_object(m, d);
    }
    merge_used_new_map(m, v);
}

fn merge_used_counts(m: &mut MarginSummary, v: &Value) {
    if let Some(map) = v.get("used_counts").and_then(Value::as_object) {
        for (k, val) in map {
            if let Some(n) = val.as_u64() {
                let e = m.used_counts.entry(k.clone()).or_insert(0);
                *e = (*e).max(n as u32);
            }
        }
    }
}

fn push_used_new_item(m: &mut MarginSummary, cat: &str, name: String) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return;
    }
    let list = m.used_new_items.entry(cat.into()).or_default();
    if !list.iter().any(|s| s == trimmed) {
        list.push(trimmed.to_string());
    }
}

fn merge_used_new_map(m: &mut MarginSummary, v: &Value) {
    for key in ["used_new", "new_items", "added"] {
        if let Some(obj) = v.get(key).and_then(Value::as_object) {
            for (cat, val) in obj {
                if let Some(arr) = val.as_array() {
                    for it in arr {
                        let name = match it {
                            Value::String(s) if !s.trim().is_empty() => Some(s.trim()),
                            Value::Object(_) => get_str(it, &["name", "path", "cmd", "query"]),
                            _ => None,
                        };
                        if let Some(n) = name {
                            push_used_new_item(m, cat, n.into());
                        }
                    }
                }
            }
        }
    }
}

fn is_pasteable_category(cat: &str) -> bool {
    matches!(cat, "files" | "edits" | "memory" | "learnings" | "skills")
}

fn push_used_item(m: &mut MarginSummary, cat: &str, name: String) {
    let paste_path = is_pasteable_category(cat).then(|| name.clone());
    let c = m.used_details.entry(cat.into()).or_default();
    if !c.items.iter().any(|i| i.name == name) {
        c.items.push(UsedItem { name, paste_path });
        c.count = c.count.max(c.items.len() as u32);
        let cnt = m.used_counts.entry(cat.into()).or_insert(0);
        *cnt = (*cnt).max(c.count);
    }
}

fn merge_used_object(m: &mut MarginSummary, v: &Value) {
    let Some(obj) = v.as_object() else {
        return;
    };
    for (cat, val) in obj {
        if matches!(cat.as_str(), "used_new" | "new_items" | "added") {
            continue;
        }
        match val {
            Value::Array(arr) => {
                for it in arr {
                    let name = match it {
                        Value::String(s) if !s.trim().is_empty() => Some(s.trim()),
                        Value::Object(_) => get_str(it, &["name", "path", "cmd", "query"]),
                        _ => None,
                    };
                    if let Some(n) = name {
                        push_used_item(m, cat, n.into());
                        let is_new = it
                            .get("is_new")
                            .or_else(|| it.get("new"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if is_new {
                            push_used_new_item(m, cat, n.into());
                        }
                    }
                }
            }
            Value::Object(co) => {
                let c = m.used_details.entry(cat.clone()).or_default();
                if let Some(n) = co.get("count").and_then(Value::as_u64) {
                    c.count = c.count.max(n as u32);
                }
                if let Some(n) = co.get("agent_count").and_then(Value::as_u64) {
                    c.agent_count = c.agent_count.max(n as u32);
                }
                let mut newly_flagged = Vec::new();
                if let Some(arr) = co.get("items").and_then(Value::as_array) {
                    for it in arr {
                        let name = match it {
                            Value::String(s) => Some(s.trim().to_string()),
                            Value::Object(_) => {
                                get_str(it, &["name", "path", "cmd", "query"]).map(Into::into)
                            }
                            _ => None,
                        };
                        if let Some(n) = name.filter(|s| !s.is_empty()) {
                            let paste_path = it
                                .get("paste_path")
                                .and_then(Value::as_str)
                                .map(Into::into)
                                .or_else(|| is_pasteable_category(cat.as_str()).then(|| n.clone()));
                            if !c.items.iter().any(|i| i.name == n) {
                                c.items.push(UsedItem {
                                    name: n.clone(),
                                    paste_path,
                                });
                            }
                            let is_new = it
                                .get("is_new")
                                .or_else(|| it.get("new"))
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            if is_new {
                                newly_flagged.push(n);
                            }
                        }
                    }
                    c.count = c.count.max(c.items.len() as u32);
                }
                for key in ["new", "new_items", "added"] {
                    if let Some(arr) = co.get(key).and_then(Value::as_array) {
                        for it in arr {
                            let name = match it {
                                Value::String(s) if !s.trim().is_empty() => Some(s.trim()),
                                Value::Object(_) => {
                                    get_str(it, &["name", "path", "cmd", "query"])
                                }
                                _ => None,
                            };
                            if let Some(n) = name {
                                newly_flagged.push(n.to_string());
                            }
                        }
                    }
                }
                if newly_flagged.is_empty() && co.get("new").is_some() {
                    let take_n = c.items.len().min(2);
                    for it in c.items.iter().rev().take(take_n) {
                        newly_flagged.push(it.name.clone());
                    }
                }
                let cnt = m.used_counts.entry(cat.clone()).or_insert(0);
                *cnt = (*cnt).max(c.count);
                for n in newly_flagged {
                    push_used_new_item(m, cat, n);
                }
            }
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    let cnt = m.used_counts.entry(cat.clone()).or_insert(0);
                    *cnt = (*cnt).max(u as u32);
                }
            }
            _ => {}
        }
    }
}

fn unquote_json_or_str(val: &Value) -> Option<Value> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if (trimmed.starts_with('"') && trimmed.ends_with('"'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']'))
                || (trimmed.starts_with('{') && trimmed.ends_with('}'))
            {
                serde_json::from_str::<Value>(trimmed)
                    .ok()
                    .or_else(|| Some(Value::String(trimmed.trim_matches('"').to_string())))
            } else {
                Some(Value::String(trimmed.trim_matches('"').to_string()))
            }
        }
        other => Some(other.clone()),
    }
}

fn unquote_str(val: Option<&Value>) -> Option<String> {
    let val = val?;
    match unquote_json_or_str(val)? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

fn is_margin_tool_call(name: &str, args: &Value) -> bool {
    if name.starts_with("margin")
        || name.contains("margin_intent")
        || name.contains("margin_overview")
        || matches!(
            name,
            "swarm_wait" | "read_board" | "post_message" | "update_steps" | "update_focus"
        )
    {
        return true;
    }
    if name == "call_mcp_tool" {
        let srv = unquote_str(args.get("ServerName")).unwrap_or_default();
        let tl = unquote_str(args.get("ToolName")).unwrap_or_default();
        if srv.starts_with("margin")
            || tl.starts_with("margin")
            || tl.contains("margin_intent")
            || tl.contains("margin_overview")
        {
            return true;
        }
    }
    false
}

fn classify_path_category(raw_path: &str) -> (&'static str, String) {
    let norm = raw_path.replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    if lower.ends_with("/skill.md") || lower == "skill.md" {
        return ("skills", raw_path.to_string());
    }
    if lower.contains("/docs/learnings/") || lower.ends_with("/docs/learnings") {
        return ("learnings", raw_path.to_string());
    }
    if lower.contains("/.agents/memories/")
        || lower.ends_with("/.agents/memories")
        || lower.contains("/.claude/projects/") && lower.contains("/memory/")
        || lower.ends_with("/memory.md")
        || lower == "memory.md"
    {
        return ("memory", raw_path.to_string());
    }
    ("files", raw_path.to_string())
}

fn classify_transcript_tool_call(call: &Value, m: &mut MarginSummary) {
    let name = call.get("name").and_then(Value::as_str).unwrap_or("");
    if name.is_empty() {
        return;
    }
    let args = call.get("args").unwrap_or(&Value::Null);

    if name == "update_steps"
        && let Some(Value::Array(steps_arr)) = args.get("steps").and_then(unquote_json_or_str)
    {
        let mut parsed = Vec::new();
        for item in steps_arr.iter().take(20) {
            let Some(text) = get_str(item, &["title", "text", "step"]) else {
                continue;
            };
            let raw_status = item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending")
                .trim()
                .to_ascii_lowercase();
            let status = match raw_status.as_str() {
                "done" | "completed" => "completed",
                "in_progress" => "in_progress",
                "skipped" => "skipped",
                "failed" => "failed",
                _ => "pending",
            };
            parsed.push(PlanStep {
                text: text.to_string(),
                status: status.to_string(),
            });
        }
        if !parsed.is_empty() {
            m.steps = parsed;
        }
        return;
    }

    if is_margin_tool_call(name, args) {
        return;
    }

    if matches!(
        name,
        "read_file"
            | "view_file"
            | "view_file_outline"
            | "write_file"
            | "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "write_to_file"
            | "list_dir"
            | "find_by_name"
            | "grep_search"
            | "read_many_files"
            | "glob"
            | "grep"
    ) {
        if let Some(Value::Array(paths)) = args
            .get("Paths")
            .or_else(|| args.get("paths"))
            .and_then(unquote_json_or_str)
        {
            for p_val in paths {
                if let Some(p) = unquote_str(Some(&p_val)) {
                    let (cat, item) = classify_path_category(&p);
                    push_used_item(m, cat, item);
                }
            }
            return;
        }
        if let Some(p) = unquote_str(
            args.get("Path")
                .or_else(|| args.get("AbsolutePath"))
                .or_else(|| args.get("TargetFile"))
                .or_else(|| args.get("DirectoryPath"))
                .or_else(|| args.get("SearchPath"))
                .or_else(|| args.get("path"))
                .or_else(|| args.get("file_path")),
        ) {
            let (cat, item) = classify_path_category(&p);
            push_used_item(m, cat, item);
        } else {
            push_used_item(m, "files", name.to_string());
        }
        return;
    }

    if matches!(
        name,
        "run_command" | "send_command_input" | "command_status" | "manage_task"
    ) {
        let label = unquote_str(
            args.get("CommandLine")
                .or_else(|| args.get("command"))
                .or_else(|| args.get("toolSummary"))
                .or_else(|| args.get("Action"))
                .or_else(|| args.get("TaskId")),
        )
        .unwrap_or_else(|| name.to_string());
        push_used_item(m, "shell", label.chars().take(240).collect());
        return;
    }

    if name == "search_web"
        || name == "read_url_content"
        || name == "read_url"
        || name.starts_with("browser_")
        || name.contains("web")
    {
        let label = unquote_str(
            args.get("query")
                .or_else(|| args.get("Query"))
                .or_else(|| args.get("Url"))
                .or_else(|| args.get("url")),
        )
        .unwrap_or_else(|| name.to_string());
        push_used_item(m, "web", label);
        return;
    }

    if matches!(
        name,
        "invoke_subagent" | "send_message" | "manage_subagents" | "swarm" | "run_workflow"
    ) {
        let label = unquote_str(
            args.get("Role")
                .or_else(|| args.get("AgentName"))
                .or_else(|| args.get("TypeName"))
                .or_else(|| args.get("action")),
        )
        .unwrap_or_else(|| name.to_string());
        push_used_item(m, "agents", label);
        return;
    }

    if name == "call_mcp_tool" {
        let srv = unquote_str(args.get("ServerName")).unwrap_or_default();
        let tl = unquote_str(args.get("ToolName")).unwrap_or_else(|| name.to_string());
        let srv_lc = srv.to_ascii_lowercase();
        if srv_lc.contains("playwright") || srv_lc.contains("chrome") || srv_lc.contains("browser") {
            push_used_item(m, "web", tl);
        }
    }
}

fn scan_transcript_used(
    allowed_roots: &[PathBuf],
    path: &Path,
    m: &mut MarginSummary,
) -> Option<u64> {
    let Ok(raw) =
        read_regular_file_tail_nofollow(path, allowed_roots, MAX_MARGIN_TRANSCRIPT_TAIL_BYTES)
    else {
        return None;
    };
    let mut latest_user_step: Option<u64> = None;
    for line in raw.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) == Some("USER_EXPLICIT")
            && let Some(step) = v.get("step_index").and_then(Value::as_u64)
        {
            latest_user_step = Some(latest_user_step.map_or(step, |cur| cur.max(step)));
        }
        if let Some(calls) = v.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                classify_transcript_tool_call(call, m);
            }
        }
        if let Some(raw_cat) = get_str(&v, &["category", "used_category"]) {
            let mapped_cat = if CANONICAL_USED_CATEGORIES.contains(&raw_cat) {
                Some(raw_cat)
            } else if LEGACY_TRANSCRIPT_CATEGORIES.contains(&raw_cat) {
                match raw_cat {
                    "edits" | "search" => Some("files"),
                    "mcp" => Some("web"),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(cat) = mapped_cat
                && let Some(name) = get_str(&v, &["name", "path", "target", "cmd"])
            {
                push_used_item(m, cat, name.into());
            }
        }
    }
    latest_user_step
}

fn scan_bg_tasks(
    allowed_roots: &[PathBuf],
    dir: &Path,
    fully_idle: Option<bool>,
    now_ms: u64,
) -> Vec<BgTaskInfo> {
    if fully_idle == Some(true) {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Some(stem) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_suffix(".log"))
        else {
            continue;
        };
        let Some(id) = stem.strip_prefix("task-") else {
            continue;
        };
        let updated_at_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if now_ms > 0 && now_ms.saturating_sub(updated_at_ms) > BG_TASK_STALE_MS {
            continue;
        }
        let description = read_bounded_under_roots(allowed_roots, &path, MAX_MARGIN_JSON_BYTES)
            .and_then(|s| {
                s.lines()
                    .map(|l| {
                        l.chars()
                            .filter(|c| !c.is_control())
                            .collect::<String>()
                            .trim()
                            .to_string()
                    })
                    .find(|l| !l.is_empty())
            })
            .map(|l| l.chars().take(120).collect())
            .unwrap_or_else(|| stem.into());
        out.push(BgTaskInfo {
            id: id.into(),
            description,
            running: true,
            updated_at_ms,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "agy-m-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn rejects_bad_cid_and_merges() {
        let base = tmp_dir("legacy");
        assert!(find_brain_dir(&base, "../bad").is_none());
        let cid = "12345678-abcd-ef01-2345-6789abcdef01";
        let m = base
            .join(".gemini/agy/brain")
            .join(cid)
            .join(".system_generated/margin");
        fs::create_dir_all(&m).unwrap();
        fs::write(
            m.join("intent.json"),
            r#"{"ask":"a","take":"t","take_ok":true,"used_counts":{"files":2}}"#,
        )
        .unwrap();
        fs::write(m.join("topics.json"), r#"{"topic":"PR"}"#).unwrap();
        fs::write(
            m.join("outcome.json"),
            r#"{"outcome":"ok","diag_ok":true,"watchdog_ok":true,"used_counts":{"shell":5}}"#,
        )
        .unwrap();
        let s = read_margin_summary(&find_brain_dir(&base, cid).unwrap());
        assert_eq!(s.topic.as_deref(), Some("PR"));
        assert_eq!(s.used_counts.get("shell"), Some(&5));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parses_full_margin_and_paste_paths() {
        let root = tmp_dir("full");
        let brain = root.join(".gemini/antigravity/brain/cid-123");
        fs::create_dir_all(brain.join(".system_generated/margin")).unwrap();
        fs::write(
            brain.join(".system_generated/margin/intent.json"),
            r#"{"ask":"fix auth","wants":"zero leaks","take":{"stance":"concern","label":"check headers","why":"dup"},"steps":[{"text":"patch","status":"done"}],"used_counts":{"files":2}}"#,
        )
        .unwrap();
        fs::write(
            brain.join(".system_generated/margin/topics.json"),
            r#"{"sess_summary":"hardening hub","topics":["auth","sse"]}"#,
        )
        .unwrap();
        fs::write(
            brain.join(".system_generated/margin/outcome.json"),
            r#"{"outcome":{"kind":"done","mark":"ok","label":"verified","hasFollowUpPause":true},"diag_items":[{"file":"lib.rs","summary":"clean"}],"elapsedMs":1200}"#,
        )
        .unwrap();
        fs::write(
            brain.join(".system_generated/margin/used.json"),
            r#"{"files":["src/lib.rs"],"edits":["src/main.rs"]}"#,
        )
        .unwrap();
        let (m, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some("cid-123"), 10_000);
        assert_eq!(m.sess_summary.as_deref(), Some("hardening hub"));
        assert_eq!(m.topic.as_deref(), Some("auth"));
        assert_eq!(m.ask.as_deref(), Some("fix auth"));
        assert!(!m.take_ok);
        assert_eq!(m.take_label.as_deref(), Some("check headers"));
        assert!(m.outcome.unwrap().has_follow_up_pause);
        assert_eq!(
            m.used_details["files"].items[0].paste_path.as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            m.used_details["edits"].items[0].paste_path.as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(m.used_details["files"].count, 2);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reaps_stale_and_fully_idle_bg_tasks() {
        let root = tmp_dir("tasks");
        let cid = "sess_abc";
        let brain = root.join(".gemini/antigravity/brain").join(cid);
        let tasks_dir = brain.join(".system_generated/tasks");
        let wd_dir = root.join(".gemini/watchdog/sessions");
        fs::create_dir_all(&tasks_dir).unwrap();
        fs::create_dir_all(&wd_dir).unwrap();
        let tf = tasks_dir.join("task-42.log");
        fs::write(&tf, "\n\x07cargo test running\nline2\n").unwrap();
        let mtime = fs::symlink_metadata(&tf)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        fs::write(
            wd_dir.join(format!("{cid}.json")),
            r#"{"status":"busy","fullyIdle":false}"#,
        )
        .unwrap();
        let (m, tasks, idle) = read_full_margin_and_tasks_with_homes(
            &brain,
            Some(&root),
            None,
            None,
            Some(cid),
            mtime + 1_000,
        );
        assert_eq!(idle, Some(false));
        assert!(m.watchdog_enabled && m.watchdog_ok);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].description, "cargo test running");
        assert!(
            read_full_margin_and_tasks_with_homes(
                &brain,
                Some(&root),
                None,
                None,
                Some(cid),
                mtime + BG_TASK_STALE_MS + 1
            )
            .1
            .is_empty()
        );
        fs::write(
            wd_dir.join(format!("{cid}.json")),
            r#"{"phase":"idle","inflight_tools":{}}"#,
        )
        .unwrap();
        assert!(
            read_full_margin_and_tasks_with_homes(
                &brain,
                Some(&root),
                None,
                None,
                Some(cid),
                mtime + 1_000
            )
            .1
            .is_empty()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn parses_real_layer1_formats_and_env_override_homes_and_large_transcript() {
        let root = tmp_dir("layer1_main");
        let external_diag = tmp_dir("ext_diag");
        let external_wd = tmp_dir("ext_wd");
        let cid = "12345678-1234-1234-1234-123456789abc";
        let brain = root.join(".gemini/antigravity/brain").join(cid);
        fs::create_dir_all(brain.join(".system_generated/margin")).unwrap();
        fs::create_dir_all(brain.join(".system_generated/logs")).unwrap();
        fs::create_dir_all(external_diag.join("pending")).unwrap();
        fs::create_dir_all(external_wd.join("sessions")).unwrap();

        fs::write(
            brain.join(".system_generated/margin/intent.json"),
            r#"{"userStep":3,"wants":"fix auth flow","take":{"stance":"concern","label":"check locks","why":"race risk","mark":"!"}}"#,
        )
        .unwrap();
        fs::write(
            brain.join(".system_generated/margin/topics.json"),
            r#"{"at":2,"summary":"hardening auth","topics":["fix auth"],"ask":"patch auth race","askUserStep":3,"running":false,"failed":false}"#,
        )
        .unwrap();
        fs::write(
            brain.join(".system_generated/margin/outcome.json"),
            r#"{"userStep":3,"finalStep":7,"kind":"needs_input","label":"needs input","summary":"pick lock strategy","items":["choose A or B"],"running":false,"failed":false}"#,
        )
        .unwrap();

        // Build > 2 MiB transcript with real Layer-1 tool calls + update_steps at the tail.
        let mut transcript = String::new();
        let pad_line = format!(
            "{{\"type\":\"PLANNER_RESPONSE\",\"step_index\":1,\"content\":\"{}\"}}\n",
            "x".repeat(4000)
        );
        for _ in 0..600 {
            transcript.push_str(&pad_line);
        }
        transcript.push_str(
            r#"{"type":"PLANNER_RESPONSE","step_index":6,"tool_calls":[{"name":"margin_intent","args":{"conversation_id":"x"}},{"name":"read_file","args":{"Path":"/repo/src/auth.rs"}},{"name":"run_command","args":{"CommandLine":"cargo test -p agy-core"}},{"name":"update_steps","args":{"steps":"[{\"title\":\"Patch auth\",\"status\":\"done\"},{\"title\":\"Verify\",\"status\":\"in_progress\"}]"}}]}"#,
        );
        transcript.push('\n');
        let tp_path = brain.join(".system_generated/logs/transcript.jsonl");
        fs::write(&tp_path, transcript.as_bytes()).unwrap();
        assert!(fs::metadata(&tp_path).unwrap().len() > MAX_MARGIN_JSON_BYTES as u64);

        // Diagnostics in external diag_home outside `root` (testing allowed_roots contains both diag_home and home).
        fs::write(
            external_diag.join("pending").join(format!("{cid}.json")),
            r#"{"pending_inject":{"/repo/src/auth.rs":{"checker":"rust","summary":"line 42: syntax error"}},"active_unfixed":{"/repo/src/other.py":{"checker":"python-ast","summary":"line 3: bad indent"}}}"#,
        )
        .unwrap();

        // Watchdog in external watchdog_home outside `root`.
        fs::write(
            external_wd.join("sessions").join(format!("{cid}.json")),
            r#"{"cid":"x","phase":"tool","last_alert":{"kind":"loop","detail":"read_file×3","ts":123},"pending_guidance":["avoid loop"]}"#,
        )
        .unwrap();

        let paths = margin_input_paths_with_homes(&brain, &root, &external_diag, &external_wd, cid);
        assert!(paths[0].as_ref().unwrap().ends_with("intent.json"));
        assert!(paths[1].as_ref().unwrap().ends_with("topics.json"));
        assert!(paths[2].as_ref().unwrap().ends_with("outcome.json"));
        assert!(paths[3].as_ref().unwrap().ends_with(".system_generated/logs/transcript.jsonl"));
        assert!(paths[4].as_ref().unwrap().starts_with(&external_diag));
        assert!(paths[5].as_ref().unwrap().starts_with(&external_wd));

        let (m, _, _) = read_full_margin_and_tasks_with_homes(
            &brain,
            Some(&root),
            Some(&external_diag),
            Some(&external_wd),
            Some(cid),
            10_000,
        );
        assert_eq!(m.wants.as_deref(), Some("fix auth flow"));
        assert_eq!(m.ask.as_deref(), Some("patch auth race"));
        assert_eq!(m.sess_summary.as_deref(), Some("hardening auth"));
        let out = m.outcome.as_ref().unwrap();
        assert_eq!(out.kind, "needs_input");
        assert_eq!(out.mark, "?");
        assert_eq!(out.label, "needs input");
        assert_eq!(out.summary.as_deref(), Some("pick lock strategy"));
        assert!(out.has_follow_up_pause);

        assert_eq!(m.steps.len(), 2);
        assert_eq!(m.steps[0].text, "Patch auth");
        assert_eq!(m.steps[0].status, "completed");
        assert_eq!(m.used_counts.get("files"), Some(&1));
        assert_eq!(m.used_counts.get("shell"), Some(&1));
        assert!(!m.used_counts.contains_key("other"));

        assert!(m.diag_enabled);
        assert!(!m.diag_ok);
        assert_eq!(m.diag_errors, 2);
        assert_eq!(m.diag_items.len(), 2);

        assert!(m.watchdog_enabled);
        assert!(!m.watchdog_ok);
        assert_eq!(m.watchdog_status.as_deref(), Some("tool"));
        assert_eq!(m.watchdog_alert.as_deref(), Some("loop: read_file×3"));

        let prev = m.to_preview();
        assert_eq!(prev.goal.as_deref(), Some("fix auth flow"));
        assert_eq!(prev.stance.as_deref(), Some("concern"));
        assert_eq!(prev.steps_done, 1);
        assert_eq!(prev.steps_total, 2);
        assert_eq!(prev.diag_errors, 2);
        assert!(!prev.watchdog_ok);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&external_diag);
        let _ = fs::remove_dir_all(&external_wd);
    }

    #[test]
    fn rejects_symlink_and_oversize_json_and_detects_playwright_and_canonical_categories() {
        let root = tmp_dir("sec");
        let cid = "cid-sec-1";
        let brain = root.join(".gemini/antigravity/brain").join(cid);
        let margin_dir = brain.join(".system_generated/margin");
        fs::create_dir_all(&margin_dir).unwrap();

        let secret = root.join("secret.json");
        fs::write(&secret, r#"{"ask":"should-not-read"}"#).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, margin_dir.join("intent.json")).unwrap();
        let (m, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        #[cfg(unix)]
        assert!(m.ask.is_none());

        let _ = fs::remove_file(margin_dir.join("intent.json"));
        let huge = format!(r#"{{"ask":"{}"}}"#, "x".repeat(MAX_MARGIN_JSON_BYTES + 128));
        fs::write(margin_dir.join("intent.json"), huge).unwrap();
        let (m, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert!(m.ask.is_none());

        fs::create_dir_all(root.join(".gemini/config")).unwrap();
        fs::write(
            root.join(".gemini/config/config.json"),
            r#"{"plugins":{"playwright":{"enabled":true}}}"#,
        )
        .unwrap();
        let (m, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert!(m.playwright_enabled);

        fs::write(
            root.join(".gemini/config/config.json"),
            r#"{"plugins":{"playwright":{"enabled":false}}}"#,
        )
        .unwrap();
        let (m, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert!(!m.playwright_enabled);
        let _ = fs::remove_file(root.join(".gemini/config/config.json"));

        fs::write(
            root.join(".gemini/mcp_config.json"),
            r#"{"mcpServers":{"playwright":{"command":"npx"}}}"#,
        )
        .unwrap();
        let (m, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert!(m.playwright_enabled);

        fs::write(
            root.join(".gemini/mcp_config.json"),
            r#"{"mcpServers":{"playwright":{"command":"npx","disabled":true}}}"#,
        )
        .unwrap();
        let (m, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert!(!m.playwright_enabled);

        assert_eq!(
            CANONICAL_USED_CATEGORIES,
            [
                "files",
                "memory",
                "learnings",
                "skills",
                "shell",
                "web",
                "agents"
            ]
        );
        fs::write(
            margin_dir.join("used.json"),
            r#"{"edits":["src/app.rs"],"skills":[{"name":"rust","is_new":true}]}"#,
        )
        .unwrap();
        let (m, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert_eq!(
            m.used_details["edits"].items[0].paste_path.as_deref(),
            Some("src/app.rs")
        );
        assert_eq!(m.used_new_items["skills"], vec!["rust".to_string()]);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_intermediate_symlinked_system_generated_dir() {
        let root = tmp_dir("inter_sym");
        let outside = tmp_dir("outside");
        let outside_margin = outside.join("margin");
        fs::create_dir_all(&outside_margin).unwrap();
        fs::write(outside_margin.join("intent.json"), r#"{"ask":"escaped"}"#).unwrap();
        let brain = root.join(".gemini/antigravity/brain/cid-sym");
        fs::create_dir_all(&brain).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, brain.join(".system_generated")).unwrap();
        let (m, _, _) = read_full_margin_and_tasks_with_homes(
            &brain,
            Some(&root),
            None,
            None,
            Some("cid-sym"),
            1_000,
        );
        #[cfg(unix)]
        assert!(m.ask.is_none());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn ignores_stale_previous_turn_and_running_outcome_json() {
        let root = tmp_dir("stale_outcome");
        let cid = "cid-stale-1";
        let brain = root.join(".gemini/antigravity/brain").join(cid);
        let margin_dir = brain.join(".system_generated/margin");
        let logs_dir = brain.join(".system_generated/logs");
        fs::create_dir_all(&margin_dir).unwrap();
        fs::create_dir_all(&logs_dir).unwrap();

        fs::write(
            margin_dir.join("intent.json"),
            r#"{"userStep":5,"wants":"second task","take":{"stance":"fine","label":"clear"}}"#,
        )
        .unwrap();
        fs::write(
            margin_dir.join("outcome.json"),
            r#"{"userStep":2,"kind":"clear","label":"old done","summary":"from turn 1"}"#,
        )
        .unwrap();
        let (m_old, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert_eq!(m_old.wants.as_deref(), Some("second task"));
        assert!(m_old.outcome.is_none());
        assert!(m_old.outcome_label.is_none());

        fs::write(
            margin_dir.join("outcome.json"),
            r#"{"userStep":5,"running":true,"kind":"clear","label":"pending"}"#,
        )
        .unwrap();
        let (m_run, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert!(m_run.outcome.is_none());
        assert!(m_run.outcome_label.is_none());

        // Matching userStep from transcript with running=false applies cleanly.
        fs::write(
            logs_dir.join("transcript.jsonl"),
            "{\"type\":\"USER_EXPLICIT\",\"step_index\":7}\n",
        )
        .unwrap();
        fs::write(
            margin_dir.join("outcome.json"),
            r#"{"userStep":7,"running":false,"kind":"clear","label":"turn 3 done"}"#,
        )
        .unwrap();
        let (m_fresh, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert_eq!(m_fresh.outcome_label.as_deref(), Some("turn 3 done"));

        // Older outcome behind transcript USER_EXPLICIT step is ignored even without intent.json update.
        fs::write(
            margin_dir.join("outcome.json"),
            r#"{"userStep":6,"running":false,"kind":"clear","label":"stale"}"#,
        )
        .unwrap();
        let (m_behind, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert!(m_behind.outcome_label.is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_pstack_json_and_reconciles_session_toggle_state() {
        let root = tmp_dir("pstack_margin");
        let cid = "cid-pstack-1";
        let brain = root.join(".gemini/antigravity/brain").join(cid);
        let margin_dir = brain.join(".system_generated/margin");
        let cfg_dir = root.join(".config/agy-pstack");
        fs::create_dir_all(&margin_dir).unwrap();
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            margin_dir.join("pstack.json"),
            r#"{"mode":"one-shot","playbook":"bug-fix"}"#,
        )
        .unwrap();
        fs::write(
            cfg_dir.join("config.json"),
            r#"{"enabled":true,"pinned_lenses":[],"sessions":{"cid-pstack-1":{"enabled":false}}}"#,
        )
        .unwrap();

        let (m_one, _, _) = read_full_margin_and_tasks_with_pstack_home(
            &brain,
            Some(&root),
            None,
            None,
            Some(&cfg_dir),
            Some(cid),
            1_000,
        );
        assert_eq!(m_one.pstack_mode.as_deref(), Some("one-shot"));
        assert_eq!(m_one.pstack_playbook.as_deref(), Some("bug-fix"));

        // Stale session pstack.json cleared when session override is false OR absent (even under global enabled=true).
        fs::write(
            margin_dir.join("pstack.json"),
            r#"{"mode":"session","playbook":"refactoring"}"#,
        )
        .unwrap();
        let (m_cleared, _, _) = read_full_margin_and_tasks_with_pstack_home(
            &brain,
            Some(&root),
            None,
            None,
            Some(&cfg_dir),
            Some(cid),
            1_000,
        );
        assert_eq!(m_cleared.pstack_mode, None);
        assert_eq!(m_cleared.pstack_playbook, None);

        fs::write(
            cfg_dir.join("config.json"),
            r#"{"enabled":true,"pinned_lenses":[],"sessions":{}}"#,
        )
        .unwrap();
        let (m_unset, _, _) = read_full_margin_and_tasks_with_pstack_home(
            &brain,
            Some(&root),
            None,
            None,
            Some(&cfg_dir),
            Some(cid),
            1_000,
        );
        assert_eq!(m_unset.pstack_mode, None);
        assert_eq!(m_unset.pstack_playbook, None);

        fs::write(
            cfg_dir.join("config.json"),
            r#"{"enabled":false,"pinned_lenses":[],"sessions":{"cid-pstack-1":{"enabled":true}}}"#,
        )
        .unwrap();
        let (m_sess, _, _) = read_full_margin_and_tasks_with_pstack_home(
            &brain,
            Some(&root),
            None,
            None,
            Some(&cfg_dir),
            Some(cid),
            1_000,
        );
        assert_eq!(m_sess.pstack_mode.as_deref(), Some("session"));
        assert_eq!(m_sess.pstack_playbook.as_deref(), Some("refactoring"));

        let _ = fs::remove_dir_all(&root);
    }
}

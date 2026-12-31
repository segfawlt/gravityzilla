use crate::security::{read_regular_file_nofollow, read_regular_file_tail_nofollow_checked};
pub use agy_protocol::session::{
    BgTaskInfo, CANONICAL_USED_CATEGORIES, DiagAlert, MarginOutcome, MarginPreview, MarginSummary,
    MarginTake, PlanStep, UsedItem,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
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
    let (transcript_user_step, transcript_bg) = if fs::symlink_metadata(&sys_transcript).is_ok() {
        scan_transcript_used(&brain_roots, &sys_transcript, &mut m)
    } else if fs::symlink_metadata(&legacy_transcript).is_ok() {
        scan_transcript_used(&brain_roots, &legacy_transcript, &mut m)
    } else {
        (None, TranscriptBgTasks::default())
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
        &transcript_bg,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlannerToolKind {
    BgAllowed,
    ManageTask,
    Exempt,
}

#[derive(Default)]
struct TranscriptBgTasks {
    seen_transcript: bool,
    truncated: bool,
    active: BTreeMap<String, Option<String>>,
    removed: BTreeSet<String>,
    list_snapshot: Option<BTreeSet<String>>,
}

impl TranscriptBgTasks {
    fn mark_removed(&mut self, id: String) {
        self.active.remove(&id);
        self.removed.insert(id.clone());
        if let Some(ref mut live) = self.list_snapshot {
            live.remove(&id);
        }
    }

    fn mark_active(&mut self, id: String, desc: Option<String>) {
        self.removed.remove(&id);
        self.active.insert(id.clone(), desc);
        if let Some(ref mut live) = self.list_snapshot {
            live.insert(id);
        }
    }

    fn apply_list_snapshot(&mut self, live_ids: BTreeSet<String>) {
        self.active.retain(|id, _| live_ids.contains(id));
        self.removed.retain(|id| !live_ids.contains(id));
        self.list_snapshot = Some(live_ids);
    }

    fn clear_all(&mut self) {
        self.active.clear();
        self.list_snapshot = Some(BTreeSet::new());
    }
}

fn sanitize_task_desc(raw: &str) -> Option<String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.chars().take(120).collect())
}

fn extract_task_id_token(s: &str) -> Option<String> {
    let tail = s.rsplit_once('/').map_or(s, |(_, r)| r);
    let rest = tail.strip_prefix("task-").or_else(|| tail.split("task-").nth(1))?;
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!id.is_empty()).then_some(id)
}

fn is_tool_call_daemon(args: &Value) -> bool {
    let parsed = unquote_json_or_str(args);
    let obj = parsed.as_ref().unwrap_or(args);
    match obj.get("IsDaemon") {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn record_planner_calls(
    v: &Value,
    planners: &mut BTreeMap<u64, Vec<PlannerToolKind>>,
) {
    let Some(step_idx) = v.get("step_index").and_then(Value::as_u64) else {
        return;
    };
    let Some(calls) = v.get("tool_calls").and_then(Value::as_array) else {
        return;
    };
    let entries = calls
        .iter()
        .map(|call| {
            let name = call.get("name").and_then(Value::as_str).unwrap_or("");
            let is_daemon = call.get("args").is_some_and(is_tool_call_daemon);
            if name == "manage_task" {
                PlannerToolKind::ManageTask
            } else if is_daemon
                || (!name.is_empty() && name != "run_command" && name != "run_workflow")
            {
                PlannerToolKind::Exempt
            } else {
                PlannerToolKind::BgAllowed
            }
        })
        .collect();
    planners.insert(step_idx, entries);
}

fn match_planner_tool_kind(
    v: &Value,
    planners: &BTreeMap<u64, Vec<PlannerToolKind>>,
) -> Option<PlannerToolKind> {
    let step_idx = v.get("step_index").and_then(Value::as_u64)?;
    let (&p_step, calls) = planners.range(..step_idx).next_back()?;
    let offset = (step_idx.checked_sub(p_step + 1)?) as usize;
    if let Some(&kind) = calls.get(offset) {
        return Some(kind);
    }
    if calls.len() == 1 {
        return Some(calls[0]);
    }
    if !calls.is_empty() && calls.iter().all(|&k| k == PlannerToolKind::Exempt) {
        return Some(PlannerToolKind::Exempt);
    }
    None
}

fn update_bg_tasks_from_generic(
    v: &Value,
    planners: &BTreeMap<u64, Vec<PlannerToolKind>>,
    bg: &mut TranscriptBgTasks,
) {
    let status = v.get("status").and_then(Value::as_str).unwrap_or("");
    let content = v.get("content").and_then(Value::as_str).unwrap_or("");
    let matched = match_planner_tool_kind(v, planners);

    if status == "RUNNING"
        && let Some(after) = content
            .split("Tool is running as a background task with task id:")
            .nth(1)
    {
        let tok = after.split_whitespace().next().unwrap_or("");
        if let Some(id) = extract_task_id_token(tok) {
            let desc = content
                .lines()
                .find_map(|l| l.trim_start().strip_prefix("Task Description:"))
                .and_then(sanitize_task_desc);
            let is_timer = desc.as_deref().is_some_and(|d| d.starts_with("Timer:"));
            if is_timer || matches!(matched, Some(PlannerToolKind::Exempt | PlannerToolKind::ManageTask)) {
                bg.mark_removed(id);
            } else if matched == Some(PlannerToolKind::BgAllowed) || (!bg.truncated && matched.is_none()) {
                bg.mark_active(id, desc);
            }
        }
    }

    if matched != Some(PlannerToolKind::ManageTask) {
        return;
    }

    for line in content.lines() {
        if (line.contains("cancelled.") || line.contains("canceled."))
            && let Some(after) = line.split("Task \"").nth(1)
            && let Some((quoted, _)) = after.split_once('"')
            && let Some(id) = extract_task_id_token(quoted)
        {
            bg.mark_removed(id);
        }
    }

    if let Some(task_line) = content
        .lines()
        .find(|l| l.trim_start().starts_with("Task:"))
        && let Some(status_line) = content
            .lines()
            .find(|l| l.trim_start().starts_with("Status:"))
        && let Some(id) = extract_task_id_token(task_line)
    {
        let st = status_line
            .trim_start()
            .strip_prefix("Status:")
            .unwrap_or("")
            .trim();
        if !st.is_empty() && !st.eq_ignore_ascii_case("RUNNING") {
            bg.mark_removed(id);
        }
    }

    if content.contains("No background tasks are currently running")
        || content.contains("You have 0 background task(s) currently running")
    {
        bg.clear_all();
    } else if let Some(after) = content
        .split("background task(s) currently running:")
        .nth(1)
    {
        let mut live_ids = BTreeSet::new();
        let json_arr = after
            .find('[')
            .and_then(|s| after.rfind(']').filter(|&e| e >= s).map(|e| &after[s..=e]))
            .and_then(|slice| serde_json::from_str::<Value>(slice).ok())
            .and_then(|val| match val {
                Value::Array(arr) => Some(arr),
                _ => None,
            });
        if let Some(arr) = json_arr {
            for item in arr {
                if let Some(id) = item
                    .get("taskId")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .and_then(extract_task_id_token)
                {
                    live_ids.insert(id);
                }
            }
        } else {
            for tok in after.split(|c: char| {
                c.is_whitespace()
                    || matches!(c, '"' | '\'' | ',' | '{' | '}' | '[' | ']' | ':' | '(' | ')')
            }) {
                let tail = tok.rsplit_once('/').map_or(tok, |(_, r)| r);
                if tail.starts_with("task-")
                    && let Some(id) = extract_task_id_token(tail)
                {
                    live_ids.insert(id);
                }
            }
        }
        bg.apply_list_snapshot(live_ids);
    }
}

fn update_bg_tasks_from_system_message(v: &Value, bg: &mut TranscriptBgTasks) {
    let content = v.get("content").and_then(Value::as_str).unwrap_or("");
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("[Message] ")
            && let Some(after_sender) = trimmed.split("sender=").nth(1)
        {
            let tok = after_sender.split_whitespace().next().unwrap_or("");
            if let Some(id) = extract_task_id_token(tok)
                && tok.contains("/task-")
            {
                let msg = trimmed
                    .split_once("content=")
                    .map(|(_, c)| c.trim())
                    .unwrap_or("");
                if !msg.starts_with("Background command is still running after ") {
                    bg.mark_removed(id);
                }
            }
        }
        if (trimmed.starts_with("[Message] ") || trimmed.starts_with("Task id \""))
            && let Some(after) = trimmed.split("Task id \"").nth(1)
            && let Some((quoted, tail)) = after.split_once('"')
            && (tail.starts_with(" finished")
                || tail.starts_with(" was canceled")
                || tail.starts_with(" was cancelled")
                || tail.starts_with(" failed"))
            && let Some(id) = extract_task_id_token(quoted)
        {
            bg.mark_removed(id);
        }
    }
}

fn scan_transcript_used(
    allowed_roots: &[PathBuf],
    path: &Path,
    m: &mut MarginSummary,
) -> (Option<u64>, TranscriptBgTasks) {
    let mut bg = TranscriptBgTasks::default();
    let Ok((raw, truncated)) =
        read_regular_file_tail_nofollow_checked(path, allowed_roots, MAX_MARGIN_TRANSCRIPT_TAIL_BYTES)
    else {
        return (None, bg);
    };
    bg.seen_transcript = true;
    bg.truncated = truncated;
    let mut latest_user_step: Option<u64> = None;
    let mut planners: BTreeMap<u64, Vec<PlannerToolKind>> = BTreeMap::new();
    let mut recent_user_steps: Vec<u64> = Vec::new();
    let mut turn_output_tokens = 0u64;
    let mut saw_turn_tokens = false;
    for line in raw.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let row_type = v.get("type").and_then(Value::as_str);
        let row_source = v.get("source").and_then(Value::as_str);
        let is_user_turn = row_type == Some("USER_EXPLICIT")
            || (row_type == Some("USER_INPUT") && row_source == Some("USER_EXPLICIT"));
        if is_user_turn {
            if let Some(step) = v.get("step_index").and_then(Value::as_u64) {
                latest_user_step = Some(latest_user_step.map_or(step, |cur| cur.max(step)));
                if recent_user_steps.last() != Some(&step) {
                    recent_user_steps.push(step);
                    if recent_user_steps.len() > 16 {
                        recent_user_steps.remove(0);
                    }
                }
            }
            turn_output_tokens = 0;
            saw_turn_tokens = false;
        }
        if row_type == Some("PLANNER_RESPONSE") {
            let is_subagent = v.get("subagent_id").is_some_and(|x| !x.is_null())
                || v.get("parent_conversation_id")
                    .is_some_and(|x| !x.is_null());
            let is_model_source = row_source.is_none() || row_source == Some("MODEL");
            if !is_subagent
                && is_model_source
                && let Some(out_tok) = v.get("output_tokens").and_then(Value::as_u64)
                && out_tok > 0
            {
                turn_output_tokens = turn_output_tokens.saturating_add(out_tok);
                saw_turn_tokens = true;
            }
            record_planner_calls(&v, &mut planners);
        } else if row_type == Some("GENERIC") {
            update_bg_tasks_from_generic(&v, &planners, &mut bg);
        } else if row_type == Some("SYSTEM_MESSAGE") {
            update_bg_tasks_from_system_message(&v, &mut bg);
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
    m.turn_user_step = latest_user_step;
    m.recent_user_steps = recent_user_steps;
    if saw_turn_tokens {
        m.turn_output_tokens = Some(turn_output_tokens);
    }
    (latest_user_step, bg)
}

fn scan_bg_tasks(
    allowed_roots: &[PathBuf],
    dir: &Path,
    fully_idle: Option<bool>,
    transcript_bg: &TranscriptBgTasks,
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
        let tx_desc = if transcript_bg.seen_transcript {
            if transcript_bg.truncated {
                if transcript_bg.removed.contains(id) {
                    continue;
                }
                if let Some(ref live) = transcript_bg.list_snapshot
                    && !live.contains(id)
                {
                    continue;
                }
                transcript_bg.active.get(id).cloned().flatten().filter(|d| !d.is_empty())
            } else {
                let Some(desc_opt) = transcript_bg.active.get(id) else {
                    continue;
                };
                desc_opt.clone().filter(|d| !d.is_empty())
            }
        } else {
            None
        };
        let description = tx_desc.unwrap_or_else(|| {
            read_bounded_under_roots(allowed_roots, &path, MAX_MARGIN_JSON_BYTES)
                .and_then(|s| s.lines().find_map(sanitize_task_desc))
                .unwrap_or_else(|| stem.into())
        });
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
    fn transcript_filters_completed_cancelled_daemon_and_timer_bg_tasks() {
        let root = tmp_dir("tx_bg_filter");
        let cid = "11111111-2222-3333-4444-555555555555";
        let brain = root.join(".gemini/antigravity/brain").join(cid);
        let tasks_dir = brain.join(".system_generated/tasks");
        let logs_dir = brain.join(".system_generated/logs");
        fs::create_dir_all(&tasks_dir).unwrap();
        fs::create_dir_all(&logs_dir).unwrap();

        let mut newest_mtime = 0u64;
        for id in ["10", "11", "12", "13", "14", "15"] {
            let tf = tasks_dir.join(format!("task-{id}.log"));
            fs::write(&tf, format!("fallback output for {id}\n")).unwrap();
            let mt = fs::symlink_metadata(&tf)
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            newest_mtime = newest_mtime.max(mt);
        }

        let lines = [
            serde_json::json!({
                "step_index": 9,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [
                    {"name": "run_command", "args": {"CommandLine": "cargo test --workspace"}},
                    {"name": "run_command", "args": {"CommandLine": "cargo build"}},
                    {"name": "run_command", "args": {"CommandLine": "sleep 60"}},
                    {"name": "run_command", "args": {"CommandLine": "dev-server", "IsDaemon": true}},
                    {"name": "schedule", "args": {"DurationSeconds": 30}}
                ]
            }),
            serde_json::json!({
                "step_index": 10,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Created At: now\nTool is running as a background task with task id: {cid}/task-10\nTask Description: cargo test --workspace\n")
            }),
            serde_json::json!({
                "step_index": 11,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-11\nTask Description: cargo build\n")
            }),
            serde_json::json!({
                "step_index": 12,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-12\nTask Description: sleep 60\n")
            }),
            serde_json::json!({
                "step_index": 13,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-13\nTask Description: dev-server\n")
            }),
            serde_json::json!({
                "step_index": 14,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-14\nTask Description: Timer: 30s\n")
            }),
            serde_json::json!({
                "step_index": 20,
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "content": format!("[Message] timestamp=now sender={cid}/task-10 priority=MESSAGE_PRIORITY_HIGH content=Background command is still running after 60s: cargo test --workspace")
            }),
            serde_json::json!({
                "step_index": 21,
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "content": format!("[Message] timestamp=now sender={cid}/task-11 priority=MESSAGE_PRIORITY_HIGH content=Task id \"{cid}/task-11\" finished with result:")
            }),
            serde_json::json!({
                "step_index": 22,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [{"name": "manage_task", "args": {"Action": "kill", "TaskId": format!("{cid}/task-12")}}]
            }),
            serde_json::json!({
                "step_index": 23,
                "type": "GENERIC",
                "status": "DONE",
                "content": format!("Task \"{cid}/task-12\" cancelled.")
            }),
            serde_json::json!({
                "step_index": 24,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [{"name": "read_file", "args": {"Path": "/tmp/margin.rs"}}]
            }),
            serde_json::json!({
                "step_index": 25,
                "type": "GENERIC",
                "status": "DONE",
                "content": "No background tasks are currently running\nTask: cid/task-10\nStatus: DONE"
            }),
            serde_json::json!({
                "step_index": 26,
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "content": format!("[Message] timestamp=now sender=subagent priority=MESSAGE_PRIORITY_HIGH content=note\nquoted sender={cid}/task-10 priority=HIGH content=done")
            }),
        ];
        let body = lines
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(logs_dir.join("transcript.jsonl"), body).unwrap();

        let (_, tasks, idle) = read_full_margin_and_tasks_with_homes(
            &brain,
            Some(&root),
            None,
            None,
            Some(cid),
            newest_mtime + 1_000,
        );
        assert_eq!(idle, None);
        assert_eq!(tasks.len(), 1, "expected only task-10 active, got {tasks:?}");
        assert_eq!(tasks[0].id, "10");
        assert_eq!(tasks[0].description, "cargo test --workspace");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn manage_task_status_and_list_reconcile_bg_tasks() {
        let root = tmp_dir("tx_bg_manage");
        let cid = "22222222-3333-4444-5555-666666666666";
        let brain = root.join(".gemini/antigravity/brain").join(cid);
        let tasks_dir = brain.join(".system_generated/tasks");
        let logs_dir = brain.join(".system_generated/logs");
        fs::create_dir_all(&tasks_dir).unwrap();
        fs::create_dir_all(&logs_dir).unwrap();

        let mut newest_mtime = 0u64;
        for id in ["20", "21", "22"] {
            let tf = tasks_dir.join(format!("task-{id}.log"));
            fs::write(&tf, format!("out {id}\n")).unwrap();
            let mt = fs::symlink_metadata(&tf)
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            newest_mtime = newest_mtime.max(mt);
        }

        let tx_path = logs_dir.join("transcript.jsonl");
        let mut lines = vec![
            serde_json::json!({
                "step_index": 19,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [
                    {"name": "run_command", "args": {"CommandLine": "cmd20"}},
                    {"name": "run_command", "args": {"CommandLine": "cmd21"}},
                    {"name": "run_command", "args": {"CommandLine": "cmd22"}}
                ]
            }),
            serde_json::json!({
                "step_index": 20,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-20\nTask Description: cmd20\n")
            }),
            serde_json::json!({
                "step_index": 21,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-21\nTask Description: cmd21\n")
            }),
            serde_json::json!({
                "step_index": 22,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-22\nTask Description: cmd22\n")
            }),
        ];
        let write_lines = |ls: &[Value]| {
            let body = ls
                .iter()
                .map(serde_json::Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            fs::write(&tx_path, body).unwrap();
        };

        lines.push(serde_json::json!({
            "step_index": 29,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [{"name": "manage_task", "args": {"Action": "status", "TaskId": format!("{cid}/task-21")}}]
        }));
        lines.push(serde_json::json!({
            "step_index": 30,
            "type": "GENERIC",
            "status": "DONE",
            "content": format!("Task: {cid}/task-21\nStatus: DONE\n")
        }));
        write_lines(&lines);
        let ids: Vec<String> = read_full_margin_and_tasks_with_homes(
            &brain,
            Some(&root),
            None,
            None,
            Some(cid),
            newest_mtime + 1_000,
        )
        .1
        .into_iter()
        .map(|t| t.id)
        .collect();
        assert_eq!(ids, vec!["20", "22"]);

        lines.push(serde_json::json!({
            "step_index": 31,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [{"name": "manage_task", "args": {"Action": "list"}}]
        }));
        lines.push(serde_json::json!({
            "step_index": 32,
            "type": "GENERIC",
            "status": "DONE",
            "content": format!("You have 1 background task(s) currently running:\n[{{\"taskId\":\"{cid}/task-22\"}}]")
        }));
        write_lines(&lines);
        let ids: Vec<String> = read_full_margin_and_tasks_with_homes(
            &brain,
            Some(&root),
            None,
            None,
            Some(cid),
            newest_mtime + 1_000,
        )
        .1
        .into_iter()
        .map(|t| t.id)
        .collect();
        assert_eq!(ids, vec!["22"]);

        lines.push(serde_json::json!({
            "step_index": 33,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [{"name": "manage_task", "args": {"Action": "list"}}]
        }));
        lines.push(serde_json::json!({
            "step_index": 34,
            "type": "GENERIC",
            "status": "DONE",
            "content": "No background tasks are currently running."
        }));
        write_lines(&lines);
        assert!(
            read_full_margin_and_tasks_with_homes(
                &brain,
                Some(&root),
                None,
                None,
                Some(cid),
                newest_mtime + 1_000,
            )
            .1
            .is_empty()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bg_task_cid_with_task_prefix_string_daemon_and_truncated_tail() {
        let root = tmp_dir("tx_bg_edge");
        let cid = "my-task-runner-1";
        let brain = root.join(".gemini/antigravity/brain").join(cid);
        let tasks_dir = brain.join(".system_generated/tasks");
        let logs_dir = brain.join(".system_generated/logs");
        fs::create_dir_all(&tasks_dir).unwrap();
        fs::create_dir_all(&logs_dir).unwrap();

        let mut newest_mtime = 0u64;
        for id in ["12", "13", "14"] {
            let tf = tasks_dir.join(format!("task-{id}.log"));
            fs::write(&tf, format!("out {id}\n")).unwrap();
            let mt = fs::symlink_metadata(&tf)
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            newest_mtime = newest_mtime.max(mt);
        }

        // Case 1: CID containing "task-" + string IsDaemon: "true".
        let lines = [
            serde_json::json!({
                "step_index": 11,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [
                    {"name": "run_command", "args": {"CommandLine": "cmd12"}},
                    {"name": "run_command", "args": {"CommandLine": "srv13", "IsDaemon": "true"}}
                ]
            }),
            serde_json::json!({
                "step_index": 12,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-12\nTask Description: cmd12\n")
            }),
            serde_json::json!({
                "step_index": 13,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-13\nTask Description: srv13\n")
            }),
            serde_json::json!({
                "step_index": 15,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [{"name": "manage_task", "args": {"Action": "list"}}]
            }),
            serde_json::json!({
                "step_index": 16,
                "type": "GENERIC",
                "status": "DONE",
                "content": format!("You have 1 background task(s) currently running:\n[{{\"taskId\":\"{cid}/task-12\",\"command\":\"tail -f task-13.log\"}}]")
            }),
        ];
        let body = lines
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(logs_dir.join("transcript.jsonl"), body).unwrap();
        let ids: Vec<String> = read_full_margin_and_tasks_with_homes(
            &brain,
            Some(&root),
            None,
            None,
            Some(cid),
            newest_mtime + 1_000,
        )
        .1
        .into_iter()
        .map(|t| t.id)
        .collect();
        assert_eq!(ids, vec!["12"]);

        // Case 2: >2 MiB truncated transcript keeps pre-cut task-14 and drops task-12 finished in tail.
        let mut big = serde_json::json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [{"name": "run_command", "args": {"CommandLine": "long-job"}}]
        })
        .to_string();
        big.push('\n');
        let pad = serde_json::json!({
            "step_index": 2,
            "type": "GENERIC",
            "status": "DONE",
            "content": "x".repeat(4096)
        })
        .to_string();
        while big.len() < MAX_MARGIN_TRANSCRIPT_TAIL_BYTES + 8192 {
            big.push_str(&pad);
            big.push('\n');
        }
        big.push_str(
            &serde_json::json!({
                "step_index": 900,
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "content": format!("[Message] timestamp=now sender={cid}/task-12 priority=MESSAGE_PRIORITY_HIGH content=Task id \"{cid}/task-12\" finished with result:")
            })
            .to_string(),
        );
        big.push('\n');
        big.push_str(
            &serde_json::json!({
                "step_index": 901,
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "content": format!("[Message] timestamp=now sender={cid}/task-13 priority=MESSAGE_PRIORITY_HIGH content=Task id \"{cid}/task-13\" finished with result:")
            })
            .to_string(),
        );
        big.push('\n');
        fs::write(logs_dir.join("transcript.jsonl"), &big).unwrap();
        let ids: Vec<String> = read_full_margin_and_tasks_with_homes(
            &brain,
            Some(&root),
            None,
            None,
            Some(cid),
            newest_mtime + 1_000,
        )
        .1
        .into_iter()
        .map(|t| t.id)
        .collect();
        assert_eq!(ids, vec!["14"]);

        // Starting task-14 after an empty manage_task(list) in a truncated tail must keep 14 active.
        for extra in [
            serde_json::json!({
                "step_index": 902,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [{"name": "manage_task", "args": {"Action": "list"}}]
            }),
            serde_json::json!({
                "step_index": 903,
                "type": "GENERIC",
                "status": "DONE",
                "content": "No background tasks are currently running."
            }),
            serde_json::json!({
                "step_index": 904,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [{"name": "run_command", "args": {"CommandLine": "restart-14"}}]
            }),
            serde_json::json!({
                "step_index": 905,
                "type": "GENERIC",
                "status": "RUNNING",
                "content": format!("Tool is running as a background task with task id: {cid}/task-14\nTask Description: restart-14\n")
            }),
        ] {
            big.push_str(&extra.to_string());
            big.push('\n');
        }
        fs::write(logs_dir.join("transcript.jsonl"), big).unwrap();
        let ids: Vec<String> = read_full_margin_and_tasks_with_homes(
            &brain,
            Some(&root),
            None,
            None,
            Some(cid),
            newest_mtime + 1_000,
        )
        .1
        .into_iter()
        .map(|t| t.id)
        .collect();
        assert_eq!(ids, vec!["14"]);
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

    #[test]
    fn sums_turn_output_tokens_after_latest_user_turn_and_excludes_subagents() {
        let root = tmp_dir("turn_tok");
        let cid = "cid-turn-tok-1";
        let brain = root.join(".gemini/antigravity/brain").join(cid);
        fs::create_dir_all(brain.join(".system_generated/logs")).unwrap();
        let tp = brain.join(".system_generated/logs/transcript.jsonl");
        let lines = [
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":0,"content":"turn1"}"#,
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","step_index":1,"output_tokens":999}"#,
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":4,"content":"turn2"}"#,
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","step_index":5,"output_tokens":120}"#,
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","step_index":6,"subagent_id":"sub-1","output_tokens":500}"#,
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","step_index":7,"parent_conversation_id":"parent-1","output_tokens":300}"#,
            r#"{"type":"PLANNER_RESPONSE","source":"MODEL","step_index":8,"output_tokens":280}"#,
        ];
        fs::write(&tp, format!("{}\n", lines.join("\n"))).unwrap();

        let (m, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 1_000);
        assert_eq!(m.turn_user_step, Some(4));
        assert_eq!(m.turn_output_tokens, Some(400));

        // After a new user turn with no model output yet, tokens stay None instead of stale 400.
        let mut appended = fs::read_to_string(&tp).unwrap();
        appended.push_str(
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":9,"content":"turn3"}"#,
        );
        appended.push('\n');
        fs::write(&tp, appended).unwrap();
        let (m3, _, _) =
            read_full_margin_and_tasks_with_homes(&brain, Some(&root), None, None, Some(cid), 2_000);
        assert_eq!(m3.turn_user_step, Some(9));
        assert_eq!(m3.turn_output_tokens, None);

        let _ = fs::remove_dir_all(&root);
    }
}

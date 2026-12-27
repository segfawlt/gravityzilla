use crate::types::{
    BgTaskInfo, DiagAlert, MarginOutcome, MarginSummary, MarginTake, PlanStep, UsedItem,
};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const BG_TASK_STALE_MS: u64 = 30 * 60 * 1000;
pub const MAX_MARGIN_JSON_BYTES: usize = 2 * 1024 * 1024;
pub const CANONICAL_USED_CATEGORIES: [&str; 7] = [
    "files",
    "memory",
    "learnings",
    "skills",
    "shell",
    "web",
    "agents",
];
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

pub fn read_margin_summary(brain_dir: &Path) -> MarginSummary {
    read_full_margin_and_tasks(brain_dir, None, None, 0).0
}

pub fn read_full_margin_and_tasks(
    brain_dir: &Path,
    home: Option<&Path>,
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

    for base in [&sys_margin, brain_dir] {
        if let Some(v) = read_json_under(brain_dir, base.join("intent.json")) {
            apply_intent(&mut m, &v);
        }
        if let Some(v) = read_json_under(brain_dir, base.join("topics.json")) {
            apply_topics(&mut m, &v);
        }
        if let Some(v) = read_json_under(brain_dir, base.join("outcome.json")) {
            apply_outcome(&mut m, &v);
        }
        if let Some(v) = read_json_under(brain_dir, base.join("used.json")) {
            merge_used_object(&mut m, &v);
            merge_used_new_map(&mut m, &v);
        }
    }
    let sys_tx = brain_dir.join(".system_generated/logs/transcript.jsonl");
    if sys_tx.is_file() {
        scan_transcript_used(brain_dir, sys_tx, &mut m);
    } else {
        scan_transcript_used(brain_dir, brain_dir.join("transcript.jsonl"), &mut m);
    }

    for (k, c) in m.used_counts.clone() {
        let e = m.used_details.entry(k).or_default();
        e.count = e.count.max(c);
    }

    if let Some(h) = home {
        m.playwright_enabled = detect_playwright_enabled(h);
    }

    if let (Some(h), Some(id)) = (home, cid)
        && is_valid_cid(id)
    {
        let diag_pending = h
            .join(".agents/diagnostics/pending")
            .join(format!("{id}.json"));
        let diag_legacy = h
            .join(".gemini/diagnostics/sessions")
            .join(format!("{id}.json"));
        if let Some(v) = read_json_under(h, diag_pending)
            .or_else(|| read_json_under(h, diag_legacy))
        {
            apply_session_diagnostics(&mut m, &v);
        }
    }

    let mut fully_idle = None;
    if let (Some(h), Some(id)) = (home, cid)
        && is_valid_cid(id)
    {
        let wd_agents = h
            .join(".agents/watchdog/sessions")
            .join(format!("{id}.json"));
        let wd_legacy = h
            .join(".gemini/watchdog/sessions")
            .join(format!("{id}.json"));
        if let Some(v) = read_json_under(h, wd_agents)
            .or_else(|| read_json_under(h, wd_legacy))
        {
            m.watchdog_enabled = true;
            m.watchdog_status = get_str(&v, &["status", "phase"]).map(str::to_string);
            m.watchdog_alert = get_str(&v, &["alert", "reason"])
                .or_else(|| v.get("last_alert").and_then(|a| get_str(a, &["detail"])))
                .map(str::to_string);
            m.watchdog_ok = v
                .get("ok")
                .and_then(Value::as_bool)
                .unwrap_or(m.watchdog_alert.is_none());
            fully_idle = v
                .get("fullyIdle")
                .or_else(|| v.get("fully_idle"))
                .and_then(Value::as_bool)
                .or_else(|| {
                    let is_idle_phase =
                        get_str(&v, &["phase"]) == Some("idle");
                    let no_inflight = v
                        .get("inflight_tools")
                        .and_then(Value::as_object)
                        .map(|o| o.is_empty())
                        .unwrap_or(true);
                    (is_idle_phase && no_inflight).then_some(true)
                });
        }
    }

    let tasks = scan_bg_tasks(
        brain_dir,
        &brain_dir.join(".system_generated/tasks"),
        fully_idle,
        now_ms,
    );
    (m, tasks, fully_idle)
}

fn read_bounded_under_root(root: &Path, path: &Path, max_bytes: usize) -> Option<String> {
    crate::security::read_regular_file_nofollow(path, &[root.to_path_buf()], max_bytes).ok()
}

fn read_json_under(root: &Path, path: PathBuf) -> Option<Value> {
    let raw = read_bounded_under_root(root, &path, MAX_MARGIN_JSON_BYTES)?;
    serde_json::from_str(&raw).ok()
}

fn detect_playwright_enabled(home: &Path) -> bool {
    if let Some(cfg) = read_json_under(home, home.join(".gemini/config/config.json"))
        && let Some(en) = cfg
            .get("plugins")
            .and_then(|p| p.get("playwright"))
            .and_then(|e| e.get("enabled"))
            .and_then(Value::as_bool)
    {
        return en;
    }
    let Some(v) = read_json_under(home, home.join(".gemini/mcp_config.json")) else {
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
    if m.diag_items.is_empty()
        && let Some(arr) = v
            .get("diag_items")
            .or_else(|| v.get("items"))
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
    if m.diag_items.is_empty()
        && let Some(obj) = v.get("active_unfixed").and_then(Value::as_object)
    {
        m.diag_items = obj
            .iter()
            .filter_map(|(file_key, val)| {
                let summary = val
                    .as_object()
                    .and_then(|_| get_str(val, &["summary", "detail", "message"]))
                    .unwrap_or("")
                    .to_string();
                let f = file_key.trim();
                (!f.is_empty()).then(|| DiagAlert {
                    file: f.into(),
                    summary,
                })
            })
            .collect();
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
    if let Some(arr) = v.get("steps").or_else(|| v.get("plan")).and_then(Value::as_array) {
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
    if m.ask.is_none() {
        m.ask = get_str(v, &["ask"]).map(Into::into);
    }
}

fn apply_outcome(m: &mut MarginSummary, v: &Value) {
    if let Some(l) = get_str(v, &["outcome_label", "outcome", "label", "status"]) {
        m.outcome_label = Some(l.into());
    }
    if let Some(o) = v.get("outcome").and_then(Value::as_object) {
        let label = o
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let outcome = MarginOutcome {
            kind: o.get("kind").and_then(Value::as_str).unwrap_or("info").into(),
            mark: o.get("mark").and_then(Value::as_str).unwrap_or("").into(),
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
    } else if let Some(kind_raw) = get_str(v, &["kind"]) {
        let default_mark = match kind_raw {
            "clear" | "done" => "✓",
            "next_step" => "→",
            "needs_input" => "?",
            "caveats" => "!",
            "blocked" => "✗",
            _ => "✓",
        };
        let mark = get_str(v, &["mark"]).unwrap_or(default_mark).to_string();
        let label = get_str(v, &["label", "outcome_label", "status"])
            .unwrap_or(kind_raw)
            .to_string();
        let summary = get_str(v, &["summary"]).map(Into::into);
        let has_follow_up_pause = v
            .get("has_follow_up_pause")
            .or_else(|| v.get("hasFollowUpPause"))
            .and_then(Value::as_bool)
            .unwrap_or(kind_raw == "next_step");
        m.outcome_label = Some(label.clone());
        m.outcome = Some(MarginOutcome {
            kind: kind_raw.into(),
            mark,
            label,
            summary,
            has_follow_up_pause,
        });
    } else if m.outcome.is_none()
        && let Some(label) = m.outcome_label.clone()
    {
        m.outcome = Some(MarginOutcome {
            kind: "done".into(),
            mark: "✓".into(),
            label,
            summary: None,
            has_follow_up_pause: false,
        });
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

fn unquote_arg_str(v: &Value) -> Option<String> {
    let raw = v.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        if let Ok(decoded) = serde_json::from_str::<String>(raw) {
            let trimmed = decoded.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        return Some(raw[1..raw.len() - 1].trim().to_string()).filter(|s| !s.is_empty());
    }
    Some(raw.to_string())
}

fn scan_transcript_used(root: &Path, path: PathBuf, m: &mut MarginSummary) {
    let Ok(raw) =
        crate::security::read_regular_file_tail_nofollow(&path, &[root.to_path_buf()], MAX_MARGIN_JSON_BYTES)
    else {
        return;
    };
    for line in raw.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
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
        if v.get("type").and_then(Value::as_str) == Some("PLANNER_RESPONSE")
            && let Some(calls) = v.get("tool_calls").and_then(Value::as_array)
        {
            for tc in calls {
                let Some(tname) = tc.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let args = tc.get("args").or_else(|| tc.get("arguments"));
                match tname {
                    "read_file" | "view_file" | "edit_file" | "write_file"
                    | "replace_file_content" | "write_to_file" | "Read" | "Edit" | "Write" => {
                        if let Some(p) = args
                            .and_then(|a| {
                                a.get("Path")
                                    .or_else(|| a.get("AbsolutePath"))
                                    .or_else(|| a.get("TargetFile"))
                                    .or_else(|| a.get("file_path"))
                                    .or_else(|| a.get("path"))
                            })
                            .and_then(unquote_arg_str)
                        {
                            let cat = if p.ends_with("SKILL.md") {
                                "skills"
                            } else if p.contains("docs/learnings/") {
                                "learnings"
                            } else if p.contains(".agents/memories") || p.ends_with("MEMORY.md") {
                                "memory"
                            } else {
                                "files"
                            };
                            push_used_item(m, cat, p);
                        }
                    }
                    "run_command" => {
                        if let Some(cmd) = args
                            .and_then(|a| a.get("CommandLine").or_else(|| a.get("command")))
                            .and_then(unquote_arg_str)
                        {
                            let clamped: String = cmd.chars().take(80).collect();
                            push_used_item(m, "shell", clamped);
                        }
                    }
                    "search_web" => {
                        if let Some(q) = args.and_then(|a| a.get("query")).and_then(unquote_arg_str)
                        {
                            push_used_item(m, "web", q);
                        }
                    }
                    "invoke_subagent" => {
                        if let Some(who) = args
                            .and_then(|a| a.get("Role").or_else(|| a.get("TypeName")))
                            .and_then(unquote_arg_str)
                        {
                            push_used_item(m, "agents", who);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn scan_bg_tasks(
    root: &Path,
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
        let description = read_bounded_under_root(root, &path, MAX_MARGIN_JSON_BYTES)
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
            "agy-m-{tag}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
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
        let (m, _, _) = read_full_margin_and_tasks(&brain, Some(&root), Some("cid-123"), 10_000);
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
        let (m, tasks, idle) =
            read_full_margin_and_tasks(&brain, Some(&root), Some(cid), mtime + 1_000);
        assert_eq!(idle, Some(false));
        assert!(m.watchdog_enabled && m.watchdog_ok);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].description, "cargo test running");
        assert!(
            read_full_margin_and_tasks(
                &brain,
                Some(&root),
                Some(cid),
                mtime + BG_TASK_STALE_MS + 1
            )
            .1
            .is_empty()
        );
        fs::write(
            wd_dir.join(format!("{cid}.json")),
            r#"{"status":"idle","fullyIdle":true}"#,
        )
        .unwrap();
        assert!(
            read_full_margin_and_tasks(&brain, Some(&root), Some(cid), mtime + 1_000)
                .1
                .is_empty()
        );
        let _ = fs::remove_dir_all(root);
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
        let (m, _, _) = read_full_margin_and_tasks(&brain, Some(&root), Some(cid), 1_000);
        #[cfg(unix)]
        assert!(m.ask.is_none());

        let _ = fs::remove_file(margin_dir.join("intent.json"));
        let huge = format!(r#"{{"ask":"{}"}}"#, "x".repeat(MAX_MARGIN_JSON_BYTES + 128));
        fs::write(margin_dir.join("intent.json"), huge).unwrap();
        let (m, _, _) = read_full_margin_and_tasks(&brain, Some(&root), Some(cid), 1_000);
        assert!(m.ask.is_none());

        fs::write(
            root.join(".gemini/mcp_config.json"),
            r#"{"mcpServers":{"playwright":{"command":"npx"}}}"#,
        )
        .unwrap();
        let (m, _, _) = read_full_margin_and_tasks(&brain, Some(&root), Some(cid), 1_000);
        assert!(m.playwright_enabled);

        fs::write(
            root.join(".gemini/mcp_config.json"),
            r#"{"mcpServers":{"playwright":{"command":"npx","disabled":true}}}"#,
        )
        .unwrap();
        let (m, _, _) = read_full_margin_and_tasks(&brain, Some(&root), Some(cid), 1_000);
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
        let (m, _, _) = read_full_margin_and_tasks(&brain, Some(&root), Some(cid), 1_000);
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
        let (m, _, _) = read_full_margin_and_tasks(&brain, Some(&root), Some("cid-sym"), 1_000);
        #[cfg(unix)]
        assert!(m.ask.is_none());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn parses_flat_outcome_real_transcript_and_agents_state_paths() {
        let root = tmp_dir("real_paths");
        let cid = "cid-real-1";
        let brain = root.join(".gemini/antigravity-cli/brain").join(cid);
        let margin_dir = brain.join(".system_generated/margin");
        let logs_dir = brain.join(".system_generated/logs");
        let diag_dir = root.join(".agents/diagnostics/pending");
        let wd_dir = root.join(".agents/watchdog/sessions");
        let cfg_dir = root.join(".gemini/config");
        fs::create_dir_all(&margin_dir).unwrap();
        fs::create_dir_all(&logs_dir).unwrap();
        fs::create_dir_all(&diag_dir).unwrap();
        fs::create_dir_all(&wd_dir).unwrap();
        fs::create_dir_all(&cfg_dir).unwrap();

        fs::write(
            margin_dir.join("outcome.json"),
            r#"{"kind":"blocked","label":"check failed","summary":"tests failed on auth","hasFollowUpPause":false}"#,
        )
        .unwrap();
        fs::write(
            margin_dir.join("topics.json"),
            r#"{"ask":"fix auth","topics":["fix auth"]}"#,
        )
        .unwrap();
        fs::write(
            logs_dir.join("transcript.jsonl"),
            concat!(
                r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"read_file","args":{"Path":"\"/repo/SKILL.md\""}},{"name":"read_file","args":{"Path":"\"/repo/docs/learnings/x.md\""}},{"name":"read_file","args":{"Path":"\"/home/u/.agents/memories/MEMORY.md\""}},{"name":"run_command","args":{"CommandLine":"\"cargo test\""}},{"name":"search_web","args":{"query":"\"rust oauth\""}},{"name":"invoke_subagent","args":{"Role":"\"Scout\""}}]}"#,
                "\n"
            ),
        )
        .unwrap();
        fs::write(
            diag_dir.join(format!("{cid}.json")),
            r#"{"active_unfixed":{"/repo/a.py":{"summary":"SyntaxError: bad indent"}}}"#,
        )
        .unwrap();
        fs::write(
            wd_dir.join(format!("{cid}.json")),
            r#"{"phase":"idle","inflight_tools":{},"last_alert":{"detail":"loop blocked"}}"#,
        )
        .unwrap();
        fs::write(
            cfg_dir.join("config.json"),
            r#"{"plugins":{"playwright":{"enabled":false}}}"#,
        )
        .unwrap();

        let (m, _, idle) = read_full_margin_and_tasks(&brain, Some(&root), Some(cid), 10_000);
        let outcome = m.outcome.expect("flat outcome parsed");
        assert_eq!(outcome.kind, "blocked");
        assert_eq!(outcome.mark, "✗");
        assert_eq!(outcome.label, "check failed");
        assert_eq!(outcome.summary.as_deref(), Some("tests failed on auth"));
        assert_eq!(m.ask.as_deref(), Some("fix auth"));
        assert_eq!(m.used_counts.get("skills"), Some(&1));
        assert_eq!(m.used_counts.get("learnings"), Some(&1));
        assert_eq!(m.used_counts.get("memory"), Some(&1));
        assert_eq!(m.used_counts.get("shell"), Some(&1));
        assert_eq!(m.used_counts.get("web"), Some(&1));
        assert_eq!(m.used_counts.get("agents"), Some(&1));
        assert!(!m.diag_ok);
        assert_eq!(m.diag_errors, 1);
        assert_eq!(m.diag_items[0].file, "/repo/a.py");
        assert_eq!(m.diag_items[0].summary, "SyntaxError: bad indent");
        assert!(m.watchdog_enabled && !m.watchdog_ok);
        assert_eq!(m.watchdog_status.as_deref(), Some("idle"));
        assert_eq!(m.watchdog_alert.as_deref(), Some("loop blocked"));
        assert_eq!(idle, Some(true));
        assert!(!m.playwright_enabled);

        let _ = fs::remove_dir_all(&root);
    }
}

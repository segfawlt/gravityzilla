use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use agy_core::model_catalog::is_non_reasoning_orchestrator_id;
use agy_protocol::session::{
    ChatMessage, EffortLevel, MessageRole, ModelEntry, ProviderKind, ToolCallView,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, BufReader};
use tokio::process::Command;

use crate::providers::acp::{
    apply_clean_worker_env, configure_child_safety, kill_process_group,
};
use crate::providers::acp_worker::{MAX_NDJSON_LINE_BYTES, read_bounded_line};

pub const DEFAULT_BTW_MAX_TURNS: usize = 12;
pub const DEFAULT_BTW_MAX_CHARS: usize = 8_000;
pub const MAX_BTW_MSG_CHARS: usize = 2_000;
pub const MAX_BTW_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_BTW_TIMEOUT: Duration = Duration::from_secs(120);
pub const BTW_CLEAN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtwTurnResult {
    pub conversation_id: String,
    pub response: String,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtwStreamEvent {
    Init {
        conversation_id: String,
    },
    TextDelta {
        step_index: i64,
        delta: String,
    },
    ToolStep(ToolCallView),
    Result(BtwTurnResult),
    LegacyResult(BtwTurnResult),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtwRunOutcome {
    pub result: Result<BtwTurnResult, String>,
    pub emitted_text_delta: bool,
    pub retryable: bool,
}

#[derive(Debug, Clone)]
pub struct BtwRunRequest {
    pub bin: PathBuf,
    pub cwd: PathBuf,
    pub question: String,
    pub snapshot: String,
    pub prior_messages: Vec<ChatMessage>,
    pub conversation_id: Option<String>,
    pub model: Option<ModelEntry>,
    pub effort: Option<EffortLevel>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub aborted: Arc<AtomicBool>,
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = text.chars().take(keep).collect();
    out.push_str("...");
    out
}

fn truncate_single_line(text: &str, limit: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() <= limit {
        return single;
    }
    let mut out: String = single.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn map_effort_to_agy(effort: EffortLevel) -> &'static str {
    match effort {
        EffortLevel::Off => "none",
        EffortLevel::Minimal => "low",
        _ => effort.as_str(),
    }
}

fn format_recent_dialogue(
    messages: &[ChatMessage],
    max_turns: usize,
    max_chars: usize,
) -> String {
    if messages.is_empty() || max_turns == 0 || max_chars == 0 {
        return String::new();
    }
    let mut turns = Vec::new();
    for msg in messages {
        let role_label = match msg.role {
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool | MessageRole::System => continue,
        };
        let text = msg.text.trim();
        if text.is_empty() {
            continue;
        }
        turns.push(format!("[{role_label}]: {}", clip_chars(text, MAX_BTW_MSG_CHARS)));
    }
    if turns.is_empty() {
        return String::new();
    }
    let start = turns.len().saturating_sub(max_turns);
    let recent = &turns[start..];
    let mut kept = Vec::new();
    let mut total = 0usize;
    for item in recent.iter().rev() {
        let item_len = item.chars().count();
        let next_len = total + item_len + usize::from(!kept.is_empty());
        if next_len > max_chars {
            if kept.is_empty() {
                kept.push(item.chars().take(max_chars).collect::<String>());
            }
            break;
        }
        kept.push(item.clone());
        total = next_len;
    }
    kept.reverse();
    kept.join("\n")
}

pub fn build_main_context_snapshot(
    messages: &[ChatMessage],
    max_turns: usize,
    max_chars: usize,
) -> String {
    format_recent_dialogue(messages, max_turns, max_chars)
}

fn build_btw_system_prompt(snapshot: &str) -> String {
    let mut parts = vec![
        "You are answering a read-only /btw side question while the user's main coding session stays separate. Give a complete, clear answer (and inspect files with read-only tools when helpful). Do not edit files or run mutating commands.".to_string(),
    ];
    let trimmed = snapshot.trim();
    if !trimmed.is_empty() {
        parts.push(format!("<main_session_context>\n{trimmed}\n</main_session_context>"));
    }
    parts.join("\n\n")
}

pub fn build_btw_prompt(
    question: &str,
    snapshot: &str,
    is_first_turn: bool,
    prior_messages: &[ChatMessage],
) -> String {
    let clean_q = question.trim();
    if !is_first_turn {
        return clean_q.to_string();
    }
    let mut parts = vec![build_btw_system_prompt(snapshot)];
    let history = format_recent_dialogue(
        prior_messages,
        DEFAULT_BTW_MAX_TURNS,
        DEFAULT_BTW_MAX_CHARS,
    );
    if !history.is_empty() {
        parts.push(format!(
            "<side_chat_history>\n{history}\n</side_chat_history>"
        ));
    }
    parts.push(format!("Question: {clean_q}"));
    parts.join("\n\n")
}

pub fn build_btw_cli_args(
    prompt: &str,
    conversation_id: Option<&str>,
    model: Option<&ModelEntry>,
    effort: Option<EffortLevel>,
) -> Vec<String> {
    let mut args = vec![
        "--output-format".into(),
        "stream-json".into(),
        "--disable-slash-commands".into(),
        "--mode".into(),
        "plan".into(),
    ];
    if let Some(m) = model
        && m.provider == ProviderKind::AntigravityAcp
        && !m.id.is_empty()
        && m.id != "default"
    {
        args.push("--model".into());
        args.push(m.id.clone());
        if !is_non_reasoning_orchestrator_id(&m.id)
            && m.has_reasoning()
            && let Some(eff) = effort
            && m.supported_efforts.contains(&eff)
        {
            args.push("--effort".into());
            args.push(map_effort_to_agy(eff).into());
        }
    }
    if let Some(cid) = conversation_id.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--conversation".into());
        args.push(cid.to_string());
    }
    // Attached form (-p=...) prevents agy from swallowing subsequent flags as the prompt.
    args.push(format!("-p={prompt}"));
    args
}

fn val_as_trimmed_str(v: Option<&Value>) -> String {
    v.and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

fn val_as_positive_u64(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64).filter(|&n| n > 0)
}

fn pick_param(params: &serde_json::Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        let val = val_as_trimmed_str(params.get(*key));
        if !val.is_empty() {
            return val;
        }
    }
    String::new()
}

fn parse_tool_params(raw: Option<&Value>) -> serde_json::Map<String, Value> {
    match raw {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::String(s)) if s.trim_start().starts_with('{') => {
            serde_json::from_str::<Value>(s)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default()
        }
        _ => serde_json::Map::new(),
    }
}

fn format_line_range(start: Option<u64>, end: Option<u64>) -> Option<String> {
    let s = start?;
    match end {
        Some(e) if e != s => Some(format!("L{s}-{e}")),
        _ => Some(format!("L{s}")),
    }
}

pub fn format_btw_tool_step(step_update: &serde_json::Map<String, Value>) -> Option<ToolCallView> {
    let step_index = step_update
        .get("step_index")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let is_active = step_update.get("state").and_then(Value::as_str) == Some("ACTIVE");
    let tool_info = step_update.get("tool_info").and_then(Value::as_object);
    let subagent_info = step_update.get("subagent_info").and_then(Value::as_object);

    let tool_name = {
        let primary = val_as_trimmed_str(step_update.get("tool_name"));
        if !primary.is_empty() {
            primary
        } else {
            let from_info = val_as_trimmed_str(tool_info.and_then(|t| t.get("name")));
            if from_info.is_empty() {
                "tool".to_string()
            } else {
                from_info
            }
        }
    };
    let lower_name = tool_name.to_ascii_lowercase();
    let params = parse_tool_params(tool_info.and_then(|t| t.get("parameters")));
    let subagents = subagent_info
        .and_then(|s| s.get("subagents"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let (kind, verb_active, verb_done, badge_glyph, badge_role, target, line_range) =
        if !subagents.is_empty() || lower_name == "invoke_subagent" {
            let labels: Vec<String> = subagents
                .iter()
                .filter_map(|entry| {
                    let rec = entry.as_object()?;
                    let role = val_as_trimmed_str(rec.get("role"));
                    if !role.is_empty() {
                        Some(role)
                    } else {
                        let tn = val_as_trimmed_str(rec.get("type_name"));
                        (!tn.is_empty()).then_some(tn)
                    }
                })
                .collect();
            let target = if !labels.is_empty() {
                labels.join(", ")
            } else {
                let p = pick_param(&params, &["Role", "role", "TypeName", "type_name"]);
                if p.is_empty() { "subagent".into() } else { p }
            };
            (
                "subagent",
                "Delegating",
                "Delegated",
                "A",
                "agent",
                target,
                None,
            )
        } else if matches!(
            lower_name.as_str(),
            "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "read_resource"
        ) {
            let raw_path = pick_param(
                &params,
                &[
                    "Path",
                    "TargetFile",
                    "AbsolutePath",
                    "File",
                    "path",
                    "file",
                    "Uri",
                ],
            );
            let lr = format_line_range(
                val_as_positive_u64(params.get("StartLine").or_else(|| params.get("start_line"))),
                val_as_positive_u64(params.get("EndLine").or_else(|| params.get("end_line"))),
            );
            let target = if raw_path.is_empty() {
                tool_name.clone()
            } else {
                Path::new(&raw_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&raw_path)
                    .to_string()
            };
            ("read", "Analyzing", "Analyzed", "R", "read", target, lr)
        } else if matches!(
            lower_name.as_str(),
            "grep_search"
                | "find_by_name"
                | "list_dir"
                | "list_resources"
                | "search_web"
                | "gemini_search_docs"
        ) {
            let p = pick_param(
                &params,
                &[
                    "Query",
                    "query",
                    "Pattern",
                    "pattern",
                    "SearchPath",
                    "DirectoryPath",
                    "Path",
                    "path",
                ],
            );
            let target = if p.is_empty() { tool_name.clone() } else { p };
            ("search", "Searching", "Searched", "S", "search", target, None)
        } else if matches!(
            lower_name.as_str(),
            "run_command" | "command_status" | "bash" | "execute"
        ) {
            let p = pick_param(&params, &["toolSummary", "CommandLine", "command", "cmd"]);
            let target = if p.is_empty() { tool_name.clone() } else { p };
            ("shell", "Running", "Ran", "$", "shell", target, None)
        } else if matches!(
            lower_name.as_str(),
            "read_url_content" | "fetch_url" | "gemini_get_doc"
        ) {
            let p = pick_param(&params, &["Url", "url", "chunk_id", "toolSummary"]);
            let target = if p.is_empty() { tool_name.clone() } else { p };
            ("fetch", "Fetching", "Fetched", "W", "web", target, None)
        } else if matches!(
            lower_name.as_str(),
            "edit_file" | "write_file" | "replace_file_content" | "multi_replace_file_content"
        ) {
            let raw_path = pick_param(&params, &["Path", "TargetFile", "path"]);
            let target = if raw_path.is_empty() {
                tool_name.clone()
            } else {
                Path::new(&raw_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&raw_path)
                    .to_string()
            };
            ("edit", "Editing", "Edited", "E", "edit", target, None)
        } else {
            let p = pick_param(&params, &["toolSummary", "ToolName", "tool_name"]);
            let target = if p.is_empty() { tool_name.clone() } else { p };
            ("tool", "Running", "Ran", "·", "tool", target, None)
        };

    let raw_error = tool_info
        .and_then(|t| t.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let first_error_line = raw_error
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| truncate_single_line(line, 90));
    let is_error = first_error_line.is_some();
    let status = if is_error {
        "error"
    } else if is_active {
        "running"
    } else {
        "done"
    };
    let id = {
        let info_id = val_as_trimmed_str(tool_info.and_then(|t| t.get("id")));
        if !info_id.is_empty() {
            info_id
        } else if step_index >= 0 {
            format!("btw-step-{step_index}")
        } else {
            format!("btw-tool-{lower_name}")
        }
    };

    Some(ToolCallView {
        id,
        kind: kind.into(),
        verb_done: verb_done.into(),
        verb_active: verb_active.into(),
        badge_glyph: badge_glyph.into(),
        badge_role: badge_role.into(),
        target: truncate_single_line(&target, 72),
        line_range,
        added: 0,
        removed: 0,
        status: status.into(),
        error_preview: first_error_line,
        raw_output: None,
        expanded: false,
    })
}

fn to_btw_turn_result(obj: &serde_json::Map<String, Value>, fallback_cid: &str) -> BtwTurnResult {
    let cid = {
        let s = val_as_trimmed_str(obj.get("conversation_id"));
        if s.is_empty() {
            fallback_cid.to_string()
        } else {
            s
        }
    };
    let response = obj
        .get("response")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let error = obj
        .get("error")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    BtwTurnResult {
        conversation_id: cid,
        response,
        status,
        error,
    }
}

pub fn parse_btw_stream_line(line: &str) -> Option<BtwStreamEvent> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let obj = val.as_object()?;
    let event_name = obj.get("event").and_then(Value::as_str).unwrap_or("");

    if event_name == "init" {
        return Some(BtwStreamEvent::Init {
            conversation_id: val_as_trimmed_str(obj.get("conversation_id")),
        });
    }
    if event_name == "step_update" {
        let step_update = obj.get("step_update").and_then(Value::as_object)?;
        let step_type = step_update
            .get("step_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        if step_type == "user_input" || step_type == "checkpoint" {
            return None;
        }
        if step_type == "agent_response" {
            let delta = step_update
                .get("text_delta")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            let step_index = step_update
                .get("step_index")
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            return Some(BtwStreamEvent::TextDelta {
                step_index,
                delta: delta.to_string(),
            });
        }
        if step_type == "tool"
            || step_update.contains_key("tool_info")
            || step_update.contains_key("subagent_info")
        {
            return format_btw_tool_step(step_update).map(BtwStreamEvent::ToolStep);
        }
        return None;
    }
    if event_name == "result" {
        let fallback_cid = val_as_trimmed_str(obj.get("conversation_id"));
        let res_obj = obj
            .get("result")
            .and_then(Value::as_object)
            .or_else(|| {
                (obj.get("status").is_some_and(Value::is_string)
                    || obj.get("error").is_some_and(Value::is_string)
                    || obj.get("response").is_some_and(Value::is_string))
                .then_some(obj)
            })?;
        return Some(BtwStreamEvent::Result(to_btw_turn_result(
            res_obj,
            &fallback_cid,
        )));
    }
    if event_name.is_empty()
        && (obj.get("response").is_some_and(Value::is_string)
            || obj.get("status").is_some_and(Value::is_string)
            || obj.get("conversation_id").is_some_and(Value::is_string))
    {
        return Some(BtwStreamEvent::LegacyResult(to_btw_turn_result(obj, "")));
    }
    None
}

fn parse_btw_json_fallback(stdout: &str) -> Result<BtwTurnResult, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err("agy returned empty output.".into());
    }
    let obj = if trimmed.starts_with('{') {
        serde_json::from_str::<Value>(trimmed).ok()
    } else {
        trimmed
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.starts_with('{'))
            .and_then(|l| serde_json::from_str::<Value>(l).ok())
    };
    let Some(map) = obj.as_ref().and_then(Value::as_object) else {
        let preview: String = trimmed.chars().take(200).collect();
        return Err(format!("Could not parse agy JSON output: {preview}"));
    };
    if map.get("event").and_then(Value::as_str) == Some("result")
        && let Some(res_obj) = map.get("result").and_then(Value::as_object)
    {
        let fallback_cid = val_as_trimmed_str(map.get("conversation_id"));
        return Ok(to_btw_turn_result(res_obj, &fallback_cid));
    }
    Ok(to_btw_turn_result(map, ""))
}

fn synthesize_steps(step_order: &[i64], response_by_step: &HashMap<i64, String>) -> String {
    step_order
        .iter()
        .filter_map(|idx| {
            let trimmed = response_by_step.get(idx)?.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

async fn run_btw_cli_turn_once(
    req: &BtwRunRequest,
    prompt: &str,
    conversation_id: Option<&str>,
    mut on_pid: impl FnMut(Option<u32>) -> bool,
    mut on_event: impl FnMut(BtwStreamEvent),
) -> BtwRunOutcome {
    if req.aborted.load(Ordering::Acquire) {
        return BtwRunOutcome {
            result: Err("Aborted".into()),
            emitted_text_delta: false,
            retryable: false,
        };
    }

    let args = build_btw_cli_args(
        prompt,
        conversation_id,
        req.model.as_ref(),
        req.effort,
    );

    let mut cmd = Command::new(&req.bin);
    if req.cwd.is_dir() {
        cmd.current_dir(&req.cwd);
    }
    apply_clean_worker_env(&mut cmd, None, None);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_child_safety(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return BtwRunOutcome {
                result: Err(format!("failed to spawn btw worker: {e}")),
                emitted_text_delta: false,
                retryable: false,
            };
        }
    };
    let child_pid = child.id();
    if !on_pid(child_pid) {
        if let Some(pid) = child_pid {
            kill_process_group(pid);
        }
        let _ = child.wait().await;
        return BtwRunOutcome {
            result: Err("Aborted".into()),
            emitted_text_delta: false,
            retryable: false,
        };
    }

    let total_bytes = Arc::new(AtomicUsize::new(0));
    let overflowed = Arc::new(AtomicBool::new(false));
    let max_bytes = req.max_output_bytes;

    let stderr_handle = child.stderr.take().map(|mut stderr| {
        let total = total_bytes.clone();
        let over = overflowed.clone();
        tokio::spawn(async move {
            let mut collected = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        let next = total.fetch_add(n, Ordering::AcqRel).saturating_add(n);
                        if next > max_bytes {
                            over.store(true, Ordering::Release);
                            if let Some(pid) = child_pid {
                                kill_process_group(pid);
                            }
                            break;
                        }
                        if collected.len() < 64 * 1024 {
                            let rem = (64usize * 1024).saturating_sub(collected.len());
                            collected.extend_from_slice(&buf[..n.min(rem)]);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            String::from_utf8_lossy(&collected).trim().to_string()
        })
    });

    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.wait().await;
            let _ = on_pid(None);
            return BtwRunOutcome {
                result: Err("btw worker stdout unavailable".into()),
                emitted_text_delta: false,
                retryable: false,
            };
        }
    };

    let mut saw_stream_event = false;
    let mut emitted_text_delta = false;
    let mut stream_cid = String::new();
    let mut step_order = Vec::<i64>::new();
    let mut response_by_step = HashMap::<i64, String>::new();
    let mut final_result: Option<BtwTurnResult> = None;
    let mut stdout_fallback = Vec::<String>::new();

    let mut stdout_read_err: Option<std::io::Error> = None;

    let run_io = async {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            let line_bytes = match read_bounded_line(&mut reader, &mut buf, MAX_NDJSON_LINE_BYTES)
                .await
            {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(e) => {
                    stdout_read_err = Some(e);
                    break;
                }
            };
            if req.aborted.load(Ordering::Acquire) {
                if let Some(pid) = child_pid {
                    kill_process_group(pid);
                }
                break;
            }
            let next = total_bytes
                .fetch_add(line_bytes.len().saturating_add(1), Ordering::AcqRel)
                .saturating_add(line_bytes.len().saturating_add(1));
            if next > max_bytes {
                overflowed.store(true, Ordering::Release);
                if let Some(pid) = child_pid {
                    kill_process_group(pid);
                }
                break;
            }
            let line = String::from_utf8_lossy(&line_bytes).into_owned();
            if let Some(ev) = parse_btw_stream_line(&line) {
                match ev {
                    BtwStreamEvent::Init { conversation_id } => {
                        saw_stream_event = true;
                        stdout_fallback.clear();
                        if !conversation_id.is_empty() {
                            stream_cid = conversation_id.clone();
                            on_event(BtwStreamEvent::Init { conversation_id });
                        }
                    }
                    BtwStreamEvent::TextDelta { step_index, delta } => {
                        saw_stream_event = true;
                        emitted_text_delta = true;
                        stdout_fallback.clear();
                        response_by_step
                            .entry(step_index)
                            .or_insert_with(|| {
                                step_order.push(step_index);
                                String::new()
                            })
                            .push_str(&delta);
                        on_event(BtwStreamEvent::TextDelta { step_index, delta });
                    }
                    BtwStreamEvent::ToolStep(tc) => {
                        saw_stream_event = true;
                        stdout_fallback.clear();
                        on_event(BtwStreamEvent::ToolStep(tc));
                    }
                    BtwStreamEvent::Result(mut res) => {
                        saw_stream_event = true;
                        stdout_fallback.clear();
                        if res.conversation_id.is_empty() {
                            res.conversation_id = stream_cid.clone();
                        }
                        final_result = Some(res);
                    }
                    BtwStreamEvent::LegacyResult(mut res) => {
                        if final_result.is_none() {
                            if res.conversation_id.is_empty() {
                                res.conversation_id = stream_cid.clone();
                            }
                            final_result = Some(res);
                        }
                    }
                }
            } else if !saw_stream_event {
                stdout_fallback.push(line);
            }
        }
        let status = child.wait().await;
        let stderr_txt = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        (status, stderr_txt)
    };

    let io_res = tokio::time::timeout(req.timeout, run_io).await;
    let _ = on_pid(None);

    let (exit_status, stderr_txt) = match io_res {
        Ok((Ok(status), stderr_txt)) => (status, stderr_txt),
        Ok((Err(e), _)) => {
            return BtwRunOutcome {
                result: Err(format!("btw worker wait error: {e}")),
                emitted_text_delta,
                retryable: false,
            };
        }
        Err(_) => {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.wait().await;
            return BtwRunOutcome {
                result: Err(format!(
                    "agy btw timed out after {}s.",
                    req.timeout.as_secs().max(1)
                )),
                emitted_text_delta,
                retryable: false,
            };
        }
    };

    if req.aborted.load(Ordering::Acquire) {
        return BtwRunOutcome {
            result: Err("Aborted".into()),
            emitted_text_delta,
            retryable: false,
        };
    }
    if overflowed.load(Ordering::Acquire) {
        return BtwRunOutcome {
            result: Err(format!("agy btw output exceeded {max_bytes} bytes.")),
            emitted_text_delta,
            retryable: false,
        };
    }
    if let Some(e) = stdout_read_err {
        return BtwRunOutcome {
            result: Err(format!("btw worker stdout read error: {e}")),
            emitted_text_delta,
            retryable: false,
        };
    }

    let code_ok = exit_status.success();
    let code_desc = exit_status
        .code()
        .map(|c| c.to_string())
        .unwrap_or_else(|| "signal".into());

    let result = if let Some(mut res) = final_result {
        if res.status == "ERROR" || res.error.is_some() {
            Err(res.error.unwrap_or_else(|| format!("agy error ({})", res.status)))
        } else {
            if res.response.is_empty() && !step_order.is_empty() {
                res.response = synthesize_steps(&step_order, &response_by_step);
            }
            if !code_ok && (res.response.is_empty() || (!res.status.is_empty() && res.status != "SUCCESS")) {
                Err(if stderr_txt.is_empty() {
                    format!("agy exited with code {code_desc}")
                } else {
                    stderr_txt
                })
            } else {
                Ok(res)
            }
        }
    } else if !step_order.is_empty() {
        if !code_ok {
            Err(if stderr_txt.is_empty() {
                format!("agy exited with code {code_desc}")
            } else {
                stderr_txt
            })
        } else {
            Ok(BtwTurnResult {
                conversation_id: stream_cid,
                response: synthesize_steps(&step_order, &response_by_step),
                status: "SUCCESS".into(),
                error: None,
            })
        }
    } else {
        match parse_btw_json_fallback(&stdout_fallback.join("\n")) {
            Ok(parsed) => {
                if parsed.status == "ERROR" || parsed.error.is_some() {
                    Err(parsed
                        .error
                        .unwrap_or_else(|| format!("agy error ({})", parsed.status)))
                } else if !code_ok && parsed.response.is_empty() {
                    Err(if stderr_txt.is_empty() {
                        format!("agy exited with code {code_desc}")
                    } else {
                        stderr_txt
                    })
                } else {
                    Ok(parsed)
                }
            }
            Err(parse_err) => Err(if stderr_txt.is_empty() {
                parse_err
            } else {
                stderr_txt
            }),
        }
    };

    let retryable = result.is_err();
    BtwRunOutcome {
        result,
        emitted_text_delta,
        retryable,
    }
}

pub async fn run_btw_turn_with_fallback(
    req: &BtwRunRequest,
    mut on_pid: impl FnMut(Option<u32>) -> bool,
    mut on_event: impl FnMut(BtwStreamEvent),
) -> BtwRunOutcome {
    let existing_cid = req
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(cid) = existing_cid {
        let prompt = build_btw_prompt(&req.question, &req.snapshot, false, &req.prior_messages);
        let first = run_btw_cli_turn_once(req, &prompt, Some(cid), &mut on_pid, &mut on_event).await;
        if first.result.is_ok()
            || first.emitted_text_delta
            || !first.retryable
            || req.aborted.load(Ordering::Acquire)
        {
            return first;
        }
        let fallback_prompt =
            build_btw_prompt(&req.question, &req.snapshot, true, &req.prior_messages);
        return run_btw_cli_turn_once(req, &fallback_prompt, None, &mut on_pid, &mut on_event).await;
    }

    let prompt = build_btw_prompt(&req.question, &req.snapshot, true, &req.prior_messages);
    run_btw_cli_turn_once(req, &prompt, None, &mut on_pid, &mut on_event).await
}

pub fn spawn_clean_btw_conversation(bin: PathBuf, cid: String) {
    let trimmed = cid.trim().to_string();
    if trimmed.is_empty() || bin.as_os_str().is_empty() {
        return;
    }
    tokio::spawn(async move {
        let mut cmd = Command::new(&bin);
        apply_clean_worker_env(&mut cmd, None, None);
        cmd.args(["conversations", "clean", "--yes", &trimmed])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_child_safety(&mut cmd);
        let Ok(mut child) = cmd.spawn() else {
            return;
        };
        let child_pid = child.id();
        if tokio::time::timeout(BTW_CLEAN_TIMEOUT, child.wait())
            .await
            .is_err()
        {
            if let Some(pid) = child_pid {
                kill_process_group(pid);
            }
            let _ = child.wait().await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: MessageRole, text: &str) -> ChatMessage {
        ChatMessage {
            id: "m".into(),
            role,
            text: text.into(),
            thought: None,
            created_at_ms: 0,
            tool_calls: Vec::new(),
            is_recovered: false,
            telemetry: None,
        }
    }

    #[test]
    fn builds_snapshot_prompt_and_readonly_args() {
        let history = vec![
            msg(MessageRole::User, "first"),
            msg(MessageRole::Tool, "ignored"),
            msg(MessageRole::Assistant, "second"),
        ];
        let snap = build_main_context_snapshot(&history, 12, 8_000);
        assert_eq!(snap, "[user]: first\n[assistant]: second");

        let p1 = build_btw_prompt("why?", &snap, true, &history);
        assert!(p1.contains("<main_session_context>"));
        assert!(p1.contains("<side_chat_history>"));
        assert!(p1.ends_with("Question: why?"));

        let p2 = build_btw_prompt(" follow up ", &snap, false, &history);
        assert_eq!(p2, "follow up");

        let model = ModelEntry {
            id: "gemini-4-neon".into(),
            name: "Gemini 4 Neon".into(),
            family: "gemini".into(),
            supported_efforts: vec![EffortLevel::Low, EffortLevel::High, EffortLevel::Off],
            provider: ProviderKind::AntigravityAcp,
            ..Default::default()
        };
        let args = build_btw_cli_args("hello", Some("cid-1"), Some(&model), Some(EffortLevel::Off));
        assert_eq!(
            args,
            vec![
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--mode",
                "plan",
                "--model",
                "gemini-4-neon",
                "--effort",
                "none",
                "--conversation",
                "cid-1",
                "-p=hello",
            ]
        );
        assert!(!args.iter().any(|a| a == "--dangerously-skip-permissions"));

        let orch = ModelEntry {
            id: "gemini-pro-orchestrator-neon".into(),
            name: "Orchestrator (Neon)".into(),
            family: "gemini".into(),
            supported_efforts: vec![EffortLevel::High],
            provider: ProviderKind::AntigravityAcp,
            ..Default::default()
        };
        let orch_args = build_btw_cli_args("hi", None, Some(&orch), Some(EffortLevel::High));
        assert!(!orch_args.iter().any(|a| a == "--effort"));
    }

    #[test]
    fn parses_stream_json_events_and_tool_steps() {
        assert_eq!(
            parse_btw_stream_line(r#"{"event":"init","conversation_id":"cid-9"}"#),
            Some(BtwStreamEvent::Init {
                conversation_id: "cid-9".into()
            })
        );
        assert_eq!(
            parse_btw_stream_line(
                r#"{"event":"step_update","step_update":{"step_index":2,"step_type":"agent_response","text_delta":"hi "}}"#
            ),
            Some(BtwStreamEvent::TextDelta {
                step_index: 2,
                delta: "hi ".into()
            })
        );
        let ev = parse_btw_stream_line(
            r#"{"event":"step_update","step_update":{"step_index":3,"state":"ACTIVE","step_type":"tool","tool_info":{"name":"read_file","parameters":{"Path":"/repo/src/lib.rs","StartLine":10,"EndLine":20}}}}"#,
        );
        match ev {
            Some(BtwStreamEvent::ToolStep(tc)) => {
                assert_eq!(tc.id, "btw-step-3");
                assert_eq!(tc.status, "running");
                assert_eq!(tc.target, "lib.rs");
                assert_eq!(tc.line_range.as_deref(), Some("L10-20"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(parse_btw_stream_line(r#"{"event":"result","result":{"conversation_id":"cid-9","status":"SUCCESS","response":"done"}}"#).is_some());
    }

    #[test]
    fn caps_side_chat_history_in_first_turn_prompt() {
        let many: Vec<ChatMessage> = (0..80)
            .map(|i| msg(MessageRole::User, &format!("msg-{i:02} {}", "x".repeat(1_500))))
            .collect();
        let prompt = build_btw_prompt("q?", "", true, &many);
        assert!(prompt.len() < 16_000, "prompt too large: {}", prompt.len());
        assert!(prompt.contains("msg-79"));
        assert!(!prompt.contains("msg-00"));
    }

    #[tokio::test]
    async fn does_not_retry_non_retryable_spawn_failure() {
        let req = BtwRunRequest {
            bin: PathBuf::from("/nonexistent/agy-btw-missing-bin"),
            cwd: PathBuf::from("."),
            question: "hi".into(),
            snapshot: String::new(),
            prior_messages: Vec::new(),
            conversation_id: Some("cid-stale".into()),
            model: None,
            effort: None,
            timeout: Duration::from_secs(2),
            max_output_bytes: 1024,
            aborted: Arc::new(AtomicBool::new(false)),
        };
        let outcome = run_btw_turn_with_fallback(&req, |_| true, |_| {}).await;
        assert!(outcome.result.is_err());
        assert!(!outcome.retryable);
    }
}

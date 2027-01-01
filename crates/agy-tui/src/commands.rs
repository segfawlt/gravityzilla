use agy_protocol::config_dto::{
    AUTO_COMPACT_MAX_TOKENS, AUTO_COMPACT_MIN_TOKENS, GEMINI_WEB_MIN_TIMEOUT_MS,
};
use agy_protocol::session::{EffortLevel, PermissionMode};
use agy_protocol::wire::{WorkspaceActionRequest, parse_folder_input};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub usage: &'static str,
    pub summary: &'static str,
}

pub const SLASH_COMMAND_SPECS: [SlashCommandSpec; 30] = [
    SlashCommandSpec { name: "agy", usage: "/agy [status|sessions|login|logout|mode <auto|plan|default>]", summary: "Control Antigravity status, auth, and mode" },
    SlashCommandSpec { name: "sessions", usage: "/sessions [workspace setup|save [name]|restore [name]|clear|status|dir|folder [path]]", summary: "Open session switcher or manage workspaces" },
    SlashCommandSpec { name: "switch", usage: "/switch [query]", summary: "Open session switcher seeded with query" },
    SlashCommandSpec { name: "models", usage: "/models [query]", summary: "Open model picker seeded with query" },
    SlashCommandSpec { name: "usage", usage: "/usage", summary: "Open detailed quota and context usage window" },
    SlashCommandSpec { name: "effort", usage: "/effort [off|minimal|low|medium|high|xhigh|max]", summary: "Set or cycle thinking effort" },
    SlashCommandSpec { name: "margin", usage: "/margin [toggle|focus|show|hide|refresh]", summary: "Toggle or control margin sidebar" },
    SlashCommandSpec { name: "keys", usage: "/keys [pin|close]", summary: "Open, pin, or close keymap overlay" },
    SlashCommandSpec { name: "btw", usage: "/btw [question]", summary: "Toggle /btw dock or send side question" },
    SlashCommandSpec { name: "mode", usage: "/mode [auto|plan|default|status]", summary: "Inspect or set permission mode" },
    SlashCommandSpec { name: "autocompact", usage: "/autocompact [on|off|status|<tokens>]", summary: "Toggle or tune auto-compaction threshold" },
    SlashCommandSpec { name: "compact", usage: "/compact", summary: "Compact active ACP session context" },
    SlashCommandSpec { name: "stop", usage: "/stop", summary: "Stop or interrupt active running task (Alt+C)" },
    SlashCommandSpec { name: "undo", usage: "/undo", summary: "Revert latest question and file edits (Alt+U)" },
    SlashCommandSpec { name: "redo", usage: "/redo", summary: "Restore last reverted question and file edits" },
    SlashCommandSpec { name: "queue", usage: "/queue [edit|drop|clear]", summary: "Edit, drop, or clear queued prompts" },
    SlashCommandSpec { name: "swarm", usage: "/swarm <task>", summary: "Launch multi-agent swarm prompt" },
    SlashCommandSpec { name: "boost", usage: "/boost <task>", summary: "Launch Boost orchestrator prompt" },
    SlashCommandSpec { name: "teamwork", usage: "/teamwork <task>", summary: "Launch teamwork orchestrator prompt" },
    SlashCommandSpec { name: "details", usage: "/details [expand|collapse|toggle]", summary: "Expand, collapse, or toggle tool details" },
    SlashCommandSpec { name: "attach", usage: "/attach [path | clipboard | send [caption] | clear | remove [index]]", summary: "Queue, inspect, remove, or send attachments" },
    SlashCommandSpec { name: "attachments", usage: "/attachments", summary: "List queued attachments" },
    SlashCommandSpec { name: "clip", usage: "/clip [last|code|<n>]", summary: "Copy last reply or fenced code block" },
    SlashCommandSpec { name: "view", usage: "/view [n]", summary: "Preview latest or indexed attachment" },
    SlashCommandSpec { name: "gw", usage: "/gw [reload|status|chats|open <cid>|save|config]", summary: "Control Gemini Web bridge" },
    SlashCommandSpec { name: "gemini-web-config", usage: "/gemini-web-config [url <u>|system on|off|project on|off|custom <text>|timeout <ms>]", summary: "Configure Gemini Web bridge settings" },
    SlashCommandSpec { name: "gemini-web-status", usage: "/gemini-web-status", summary: "Show Gemini Web bridge status" },
    SlashCommandSpec { name: "poteto-mode", usage: "/poteto-mode [on|off|status|<task>]", summary: "Run task in poteto-mode (Alt+Enter locks for chat)" },
    SlashCommandSpec { name: "pstack", usage: "/pstack [on|off|status|session|lens|<task>]", summary: "Control pstack router, lenses, or run one-shot task" },
    SlashCommandSpec { name: "trash", usage: "/trash", summary: "Open deleted sessions trash (7-day retention)" },
];

pub const CORE_PI_COMMAND_SPECS: &[SlashCommandSpec] = &[
    SlashCommandSpec { name: "model", usage: "/model [query]", summary: "Open model picker seeded with query" },
    SlashCommandSpec { name: "folder", usage: "/folder [path] [-w <slug>]", summary: "Open project folder picker or create session in path" },
    SlashCommandSpec { name: "cd", usage: "/cd [path] [-w <slug>]", summary: "Open project folder picker or create session in path" },
    SlashCommandSpec { name: "new", usage: "/new [path] [-w <slug>]", summary: "Create a new session in cwd or worktree" },
    SlashCommandSpec { name: "clear", usage: "/clear", summary: "Start a fresh session in current folder" },
    SlashCommandSpec { name: "rename", usage: "/rename [title]", summary: "Rename active session" },
    SlashCommandSpec { name: "close", usage: "/close", summary: "Close active session" },
    SlashCommandSpec { name: "delete", usage: "/delete", summary: "Move active session to trash after confirmation" },
    SlashCommandSpec { name: "fork", usage: "/fork", summary: "Fork active session" },
    SlashCommandSpec { name: "copy", usage: "/copy", summary: "Copy last reply to clipboard" },
    SlashCommandSpec { name: "resume", usage: "/resume", summary: "Open session switcher" },
    SlashCommandSpec { name: "reload", usage: "/reload", summary: "Reload config and bootstrap from hub" },
    SlashCommandSpec { name: "help", usage: "/help", summary: "Open keymap help overlay" },
    SlashCommandSpec { name: "hotkeys", usage: "/hotkeys", summary: "Open keymap help overlay" },
    SlashCommandSpec { name: "cancel", usage: "/cancel", summary: "Stop or interrupt active running task (Alt+C)" },
    SlashCommandSpec { name: "quit", usage: "/quit", summary: "Quit agy-tui client (/q)" },
    SlashCommandSpec { name: "exit", usage: "/exit", summary: "Quit agy-tui client" },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyCmdAction {
    Status,
    Sessions,
    Login,
    Logout,
    Mode(PermissionMode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarginCmdAction {
    Toggle,
    Focus,
    Show,
    Hide,
    Refresh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeysCmdAction {
    Open,
    Pin,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeCmdAction {
    Status,
    Set(PermissionMode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoCompactCmdAction {
    Status,
    SetEnabled(bool),
    SetThreshold(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrchestratorKind {
    Swarm,
    Boost,
    Teamwork,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailsCmdAction {
    Toggle,
    ExpandAll,
    CollapseAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachCmd {
    List,
    Clipboard,
    QueuePath(String),
    Send { caption: Option<String> },
    Clear,
    Remove(Option<usize>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipTarget {
    LastReply,
    CodeBlock(Option<usize>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GwCmdAction {
    Reload,
    Status,
    Chats,
    Open(String),
    OpenActive,
    Save,
    Config,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeminiWebConfigAction {
    Show,
    Url(String),
    System(bool),
    Project(bool),
    Custom(String),
    TimeoutMs(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PotetoModeCmdAction {
    ToggleSession,
    SetSession(bool),
    Status,
    RunTask { task: String },
    LockAndRunTask { task: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueCmdAction {
    Edit,
    Drop,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Agy(AgyCmdAction),
    Sessions(Option<WorkspaceActionRequest>),
    Switch { query: String },
    Models { query: String },
    Usage,
    OpenFolder {
        path: Option<String>,
        worktree_slug: Option<String>,
    },
    NewSession {
        path: Option<String>,
        worktree_slug: Option<String>,
    },
    ClearSession,
    Quit,
    Rename { title: Option<String> },
    CloseActive,
    DeleteActive,
    Trash,
    ForkActive,
    Reload,
    Effort(Option<EffortLevel>),
    Margin(MarginCmdAction),
    Keys(KeysCmdAction),
    Btw { question: Option<String> },
    Mode(ModeCmdAction),
    AutoCompact(AutoCompactCmdAction),
    Compact,
    CancelTurn,
    UndoTurn,
    RedoTurn,
    Queue(QueueCmdAction),
    Orchestrator { kind: OrchestratorKind, task: String },
    Details(DetailsCmdAction),
    Attach(AttachCmd),
    Clip(ClipTarget),
    View(Option<usize>),
    Gw(GwCmdAction),
    GeminiWebConfig(GeminiWebConfigAction),
    GeminiWebStatus,
    PotetoMode(PotetoModeCmdAction),
    DynamicAcp { raw: String },
}

pub fn autocomplete_slash_commands(
    input: &str,
    dynamic_acp_commands: &[String],
) -> Vec<(String, String)> {
    let trimmed = input.trim_start();
    if !trimmed.starts_with('/') || trimmed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let prefix = trimmed[1..].to_ascii_lowercase();
    if prefix.contains('/') {
        return Vec::new();
    }

    let mut matches: Vec<(String, String)> = SLASH_COMMAND_SPECS
        .iter()
        .filter(|spec| spec.name.starts_with(prefix.as_str()))
        .map(|spec| (spec.usage.to_string(), spec.summary.to_string()))
        .collect();

    for raw_cmd in dynamic_acp_commands {
        let name = raw_cmd.trim().trim_start_matches('/');
        if name.is_empty() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower.starts_with(prefix.as_str())
            && !SLASH_COMMAND_SPECS.iter().any(|spec| spec.name == lower)
        {
            matches.push((format!("/{name}"), "ACP command".to_string()));
        }
    }

    matches
}

pub fn autocomplete_composer_slash_commands(
    input: &str,
    dynamic_acp_commands: &[String],
) -> Vec<(String, String)> {
    let trimmed = input.trim_start();
    if !trimmed.starts_with('/') || trimmed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let prefix = trimmed[1..].to_ascii_lowercase();
    if prefix.contains('/') {
        return Vec::new();
    }

    let mut seen = std::collections::HashSet::new();
    let mut matches: Vec<(String, String)> = Vec::new();

    for spec in CORE_PI_COMMAND_SPECS.iter().chain(SLASH_COMMAND_SPECS.iter()) {
        if spec.name.starts_with(prefix.as_str()) && seen.insert(spec.name.to_ascii_lowercase()) {
            matches.push((spec.usage.to_string(), spec.summary.to_string()));
        }
    }

    for raw_cmd in dynamic_acp_commands {
        let name = raw_cmd.trim().trim_start_matches('/');
        if name.is_empty() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower.starts_with(prefix.as_str()) && seen.insert(lower) {
            matches.push((format!("/{name}"), "ACP command".to_string()));
        }
    }

    matches
}

pub fn parse_slash_command(
    input: &str,
    dynamic_acp_commands: &[String],
) -> Option<Result<SlashCommand, String>> {
    let trimmed = input.trim_start();
    let after_slash = trimmed.strip_prefix('/')?;

    let (cmd_token, rest) = match after_slash.find(char::is_whitespace) {
        Some(idx) => (&after_slash[..idx], after_slash[idx..].trim()),
        None => (after_slash, ""),
    };

    if cmd_token.contains('/') {
        return None;
    }

    let cmd_name = cmd_token.to_ascii_lowercase();
    if cmd_name.is_empty() {
        return Some(Err(
            "Unknown command '/'. Type /keys or / for commands.".to_string(),
        ));
    }

    let parsed = match cmd_name.as_str() {
        "agy" => parse_agy(rest),
        "sessions" => parse_sessions(rest),
        "switch" => Ok(SlashCommand::Switch {
            query: rest.to_string(),
        }),
        "models" | "model" => Ok(SlashCommand::Models {
            query: rest.to_string(),
        }),
        "usage" => Ok(SlashCommand::Usage),
        "folder" | "cd" => Ok(parse_open_folder(rest)),
        "new" => parse_new_session(rest),
        "clear" => Ok(SlashCommand::ClearSession),
        "q" | "quit" | "exit" => Ok(SlashCommand::Quit),
        "help" | "hotkeys" => Ok(SlashCommand::Keys(KeysCmdAction::Open)),
        "rename" => Ok(SlashCommand::Rename {
            title: non_empty(rest),
        }),
        "close" => Ok(SlashCommand::CloseActive),
        "delete" => Ok(SlashCommand::DeleteActive),
        "trash" => Ok(SlashCommand::Trash),
        "fork" => Ok(SlashCommand::ForkActive),
        "copy" => Ok(SlashCommand::Clip(ClipTarget::LastReply)),
        "resume" => Ok(SlashCommand::Sessions(None)),
        "reload" => Ok(SlashCommand::Reload),
        "effort" => parse_effort(rest),
        "margin" => parse_margin(rest),
        "keys" => parse_keys(rest),
        "btw" => Ok(SlashCommand::Btw {
            question: non_empty(rest),
        }),
        "mode" => parse_mode(rest),
        "autocompact" => parse_autocompact(rest),
        "compact" => Ok(SlashCommand::Compact),
        "stop" | "cancel" => Ok(SlashCommand::CancelTurn),
        "undo" => Ok(SlashCommand::UndoTurn),
        "redo" => Ok(SlashCommand::RedoTurn),
        "queue" => parse_queue(rest),
        "swarm" => parse_orchestrator(OrchestratorKind::Swarm, rest),
        "boost" => parse_orchestrator(OrchestratorKind::Boost, rest),
        "teamwork" => parse_orchestrator(OrchestratorKind::Teamwork, rest),
        "details" => parse_details(rest),
        "attach" => parse_attach(rest),
        "attachments" => Ok(SlashCommand::Attach(AttachCmd::List)),
        "clip" => parse_clip(rest),
        "view" => parse_view(rest),
        "gw" => parse_gw(rest),
        "gemini-web-config" => parse_gemini_web_config(rest),
        "gemini-web-status" => Ok(SlashCommand::GeminiWebStatus),
        "poteto-mode" => parse_poteto_mode(rest),
        "pstack" => parse_pstack_shortcut(trimmed, rest),
        _ => {
            let is_dynamic = dynamic_acp_commands.iter().any(|c| {
                c.trim()
                    .trim_start_matches('/')
                    .eq_ignore_ascii_case(&cmd_name)
            });
            if is_dynamic {
                Ok(SlashCommand::DynamicAcp {
                    raw: trimmed.to_string(),
                })
            } else {
                Err(format!(
                    "Unknown command '/{cmd_name}'. Type /keys or / for commands."
                ))
            }
        }
    };

    Some(parsed)
}

pub fn command_drains_attachments(cmd: &SlashCommand) -> bool {
    matches!(
        cmd,
        SlashCommand::Attach(AttachCmd::Send { .. })
            | SlashCommand::PotetoMode(PotetoModeCmdAction::LockAndRunTask { .. })
    )
}

fn parse_poteto_mode(rest: &str) -> Result<SlashCommand, String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Ok(SlashCommand::PotetoMode(PotetoModeCmdAction::ToggleSession));
    }
    if !trimmed.contains(char::is_whitespace) {
        match trimmed.to_ascii_lowercase().as_str() {
            "on" => return Ok(SlashCommand::PotetoMode(PotetoModeCmdAction::SetSession(true))),
            "off" => return Ok(SlashCommand::PotetoMode(PotetoModeCmdAction::SetSession(false))),
            "status" => return Ok(SlashCommand::PotetoMode(PotetoModeCmdAction::Status)),
            "clear" | "help" => {
                return Ok(SlashCommand::DynamicAcp {
                    raw: format!("/poteto-mode {trimmed}"),
                });
            }
            _ => {}
        }
    }
    Ok(SlashCommand::PotetoMode(PotetoModeCmdAction::RunTask {
        task: trimmed.to_string(),
    }))
}

fn parse_pstack_shortcut(full_raw: &str, rest: &str) -> Result<SlashCommand, String> {
    let trimmed = rest.trim();
    if !trimmed.contains(['\n', '\r']) {
        let mut parts = trimmed.split_whitespace();
        if let (Some(head), Some(sub), None) = (parts.next(), parts.next(), parts.next())
            && head.eq_ignore_ascii_case("session")
        {
            match sub.to_ascii_lowercase().as_str() {
                "on" => return Ok(SlashCommand::PotetoMode(PotetoModeCmdAction::SetSession(true))),
                "off" => return Ok(SlashCommand::PotetoMode(PotetoModeCmdAction::SetSession(false))),
                _ => {}
            }
        }
    }
    Ok(SlashCommand::DynamicAcp {
        raw: full_raw.to_string(),
    })
}

pub fn expand_orchestrator_prompt(kind: OrchestratorKind, task: &str) -> String {
    let task = task.trim();
    match kind {
        OrchestratorKind::Swarm => format!(
            "Coordinate a parallel multi-agent swarm to complete this task.\n\
             Decompose into independent slices, assign clear owned files per agent, verify results together, and report concisely.\n\n\
             Task:\n{task}"
        ),
        OrchestratorKind::Boost => format!(
            "Use Boost orchestration mode for maximum quality and speed.\n\
             Plan concisely, inspect grounded facts first, execute scoped changes cleanly, and run targeted verification before finishing.\n\n\
             Task:\n{task}"
        ),
        OrchestratorKind::Teamwork => format!(
            "Operate in structured teamwork mode.\n\
             Split exploration, implementation, and adversarial review into clear handoffs with no overlapping writes, then summarize verified outcomes.\n\n\
             Task:\n{task}"
        ),
    }
}

fn non_empty(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn parse_permission_mode(raw: &str) -> Option<PermissionMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(PermissionMode::Auto),
        "plan" => Some(PermissionMode::Plan),
        "default" => Some(PermissionMode::Default),
        _ => None,
    }
}

fn parse_on_off(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" => Some(true),
        "off" | "false" | "0" => Some(false),
        _ => None,
    }
}

fn parse_one_based_index(raw: &str, usage: &str) -> Result<usize, String> {
    let idx = raw
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("Usage: {usage}"))?;
    if idx == 0 {
        return Err(format!("Index must be >= 1. Usage: {usage}"));
    }
    Ok(idx)
}

fn parse_agy(rest: &str) -> Result<SlashCommand, String> {
    if rest.is_empty() {
        return Ok(SlashCommand::Agy(AgyCmdAction::Status));
    }
    let mut parts = rest.split_whitespace();
    let sub = parts.next().unwrap_or("").to_ascii_lowercase();
    match sub.as_str() {
        "status" => Ok(SlashCommand::Agy(AgyCmdAction::Status)),
        "sessions" => Ok(SlashCommand::Agy(AgyCmdAction::Sessions)),
        "login" => Ok(SlashCommand::Agy(AgyCmdAction::Login)),
        "logout" => Ok(SlashCommand::Agy(AgyCmdAction::Logout)),
        "mode" => {
            let mode_str = parts
                .next()
                .ok_or_else(|| "Usage: /agy mode <auto|plan|default>".to_string())?;
            let mode = parse_permission_mode(mode_str)
                .ok_or_else(|| "Usage: /agy mode <auto|plan|default>".to_string())?;
            Ok(SlashCommand::Agy(AgyCmdAction::Mode(mode)))
        }
        _ => Err("Usage: /agy [status|sessions|login|logout|mode <auto|plan|default>]".to_string()),
    }
}

fn parse_open_folder(rest: &str) -> SlashCommand {
    let parsed = parse_folder_input(rest);
    SlashCommand::OpenFolder {
        path: non_empty(&parsed.path_query),
        worktree_slug: parsed.worktree_slug,
    }
}

fn parse_sessions(rest: &str) -> Result<SlashCommand, String> {
    if rest.is_empty() {
        return Ok(SlashCommand::Sessions(None));
    }
    let mut parts = rest.split_whitespace();
    let first = parts.next().unwrap_or("").to_ascii_lowercase();
    if matches!(first.as_str(), "dir" | "folder") {
        let tail = rest
            .split_once(char::is_whitespace)
            .map(|(_, r)| r.trim())
            .unwrap_or("");
        return Ok(parse_open_folder(tail));
    }
    if first != "workspace" {
        return Err(
            "Usage: /sessions [dir|folder [path]|workspace setup|save [name]|restore [name]|clear|status]"
                .to_string(),
        );
    }
    let Some(action) = parts.next() else {
        return Err(
            "Usage: /sessions workspace <setup|save [name]|restore [name]|clear|status>"
                .to_string(),
        );
    };
    let tail = rest
        .split_once(action)
        .map(|(_, r)| r.trim())
        .unwrap_or("");
    let req = match action.to_ascii_lowercase().as_str() {
        "setup" | "save" => WorkspaceActionRequest::Save {
            name: non_empty(tail),
        },
        "restore" => WorkspaceActionRequest::Restore {
            name: non_empty(tail),
        },
        "clear" => WorkspaceActionRequest::Clear,
        "status" => WorkspaceActionRequest::Status,
        _ => {
            return Err(
                "Usage: /sessions workspace <setup|save [name]|restore [name]|clear|status>"
                    .to_string(),
            );
        }
    };
    Ok(SlashCommand::Sessions(Some(req)))
}

fn parse_effort(rest: &str) -> Result<SlashCommand, String> {
    if rest.is_empty() {
        return Ok(SlashCommand::Effort(None));
    }
    let level = EffortLevel::parse_lossy(rest)
        .ok_or_else(|| "Usage: /effort [off|minimal|low|medium|high|xhigh|max]".to_string())?;
    Ok(SlashCommand::Effort(Some(level)))
}

fn parse_margin(rest: &str) -> Result<SlashCommand, String> {
    let action = match rest.to_ascii_lowercase().as_str() {
        "" | "toggle" => MarginCmdAction::Toggle,
        "focus" => MarginCmdAction::Focus,
        "show" => MarginCmdAction::Show,
        "hide" => MarginCmdAction::Hide,
        "refresh" => MarginCmdAction::Refresh,
        _ => return Err("Usage: /margin [toggle|focus|show|hide|refresh]".to_string()),
    };
    Ok(SlashCommand::Margin(action))
}

fn parse_keys(rest: &str) -> Result<SlashCommand, String> {
    let action = match rest.to_ascii_lowercase().as_str() {
        "" | "open" => KeysCmdAction::Open,
        "pin" => KeysCmdAction::Pin,
        "close" => KeysCmdAction::Close,
        _ => return Err("Usage: /keys [pin|close]".to_string()),
    };
    Ok(SlashCommand::Keys(action))
}

fn parse_mode(rest: &str) -> Result<SlashCommand, String> {
    let lower = rest.to_ascii_lowercase();
    let action = match lower.as_str() {
        "" | "status" => ModeCmdAction::Status,
        _ => {
            let mode = parse_permission_mode(&lower).ok_or_else(|| {
                "Usage: /mode [auto|plan|default|status]".to_string()
            })?;
            ModeCmdAction::Set(mode)
        }
    };
    Ok(SlashCommand::Mode(action))
}

fn parse_autocompact(rest: &str) -> Result<SlashCommand, String> {
    let lower = rest.to_ascii_lowercase();
    let action = match lower.as_str() {
        "" | "status" => AutoCompactCmdAction::Status,
        "on" => AutoCompactCmdAction::SetEnabled(true),
        "off" => AutoCompactCmdAction::SetEnabled(false),
        _ => {
            let tokens = rest
                .parse::<u64>()
                .map_err(|_| "Usage: /autocompact [on|off|status|<tokens>]".to_string())?;
            let clamped = tokens.clamp(AUTO_COMPACT_MIN_TOKENS, AUTO_COMPACT_MAX_TOKENS);
            AutoCompactCmdAction::SetThreshold(clamped)
        }
    };
    Ok(SlashCommand::AutoCompact(action))
}

fn parse_orchestrator(kind: OrchestratorKind, rest: &str) -> Result<SlashCommand, String> {
    let name = match kind {
        OrchestratorKind::Swarm => "swarm",
        OrchestratorKind::Boost => "boost",
        OrchestratorKind::Teamwork => "teamwork",
    };
    if rest.is_empty() {
        return Err(format!("Usage: /{name} <task>"));
    }
    Ok(SlashCommand::Orchestrator {
        kind,
        task: rest.to_string(),
    })
}

fn parse_new_session(rest: &str) -> Result<SlashCommand, String> {
    const USAGE: &str = "Usage: /new [path] [-w <slug>]";
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    let mut path: Option<String> = None;
    let mut worktree_slug: Option<String> = None;
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "-w" {
            let Some(slug) = tokens.get(i + 1).copied().filter(|s| !s.is_empty() && !s.starts_with('-')) else {
                return Err(USAGE.to_string());
            };
            if worktree_slug.is_some() {
                return Err(USAGE.to_string());
            }
            worktree_slug = Some(slug.to_string());
            i += 2;
        } else if path.is_none() {
            path = Some(tokens[i].to_string());
            i += 1;
        } else {
            return Err(USAGE.to_string());
        }
    }
    Ok(SlashCommand::NewSession {
        path,
        worktree_slug,
    })
}

fn parse_details(rest: &str) -> Result<SlashCommand, String> {
    let action = match rest.to_ascii_lowercase().as_str() {
        "" | "toggle" | "latest" => DetailsCmdAction::Toggle,
        "expand" | "open" | "all" => DetailsCmdAction::ExpandAll,
        "collapse" | "close" | "none" => DetailsCmdAction::CollapseAll,
        _ => return Err("Usage: /details [expand|collapse|toggle]".to_string()),
    };
    Ok(SlashCommand::Details(action))
}

fn parse_attach(rest: &str) -> Result<SlashCommand, String> {
    if rest.is_empty() {
        return Ok(SlashCommand::Attach(AttachCmd::List));
    }
    let (head, tail) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    let cmd = match head.to_ascii_lowercase().as_str() {
        "clear" => AttachCmd::Clear,
        "clipboard" | "paste" if tail.is_empty() => AttachCmd::Clipboard,
        "remove" => {
            let idx = if tail.is_empty() {
                None
            } else {
                Some(parse_one_based_index(tail, "/attach remove [index]")?)
            };
            AttachCmd::Remove(idx)
        }
        "send" => AttachCmd::Send {
            caption: non_empty(tail),
        },
        _ => AttachCmd::QueuePath(rest.to_string()),
    };
    Ok(SlashCommand::Attach(cmd))
}

fn parse_clip(rest: &str) -> Result<SlashCommand, String> {
    let lower = rest.to_ascii_lowercase();
    let target = match lower.as_str() {
        "" | "last" | "latest" => ClipTarget::LastReply,
        "code" => ClipTarget::CodeBlock(None),
        _ => ClipTarget::CodeBlock(Some(parse_one_based_index(rest, "/clip [last|code|<n>]")?)),
    };
    Ok(SlashCommand::Clip(target))
}

fn parse_view(rest: &str) -> Result<SlashCommand, String> {
    match rest.to_ascii_lowercase().as_str() {
        "" | "open" | "latest" => return Ok(SlashCommand::View(None)),
        _ => {}
    }
    let idx = parse_one_based_index(rest, "/view [n]")?;
    Ok(SlashCommand::View(Some(idx)))
}

fn parse_queue(rest: &str) -> Result<SlashCommand, String> {
    let action = match rest.trim().to_ascii_lowercase().as_str() {
        "" | "edit" | "pop" => QueueCmdAction::Edit,
        "drop" | "remove" | "cancel" => QueueCmdAction::Drop,
        "clear" | "all" => QueueCmdAction::Clear,
        _ => return Err("Usage: /queue [edit|drop|clear]".to_string()),
    };
    Ok(SlashCommand::Queue(action))
}

fn parse_gw(rest: &str) -> Result<SlashCommand, String> {
    if rest.is_empty() {
        return Ok(SlashCommand::Gw(GwCmdAction::Status));
    }
    let (head, tail) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    let action = match head.to_ascii_lowercase().as_str() {
        "reload" | "sync" => GwCmdAction::Reload,
        "status" => GwCmdAction::Status,
        "chats" => GwCmdAction::Chats,
        "save" => GwCmdAction::Save,
        "config" => GwCmdAction::Config,
        "open" => {
            if tail.is_empty() {
                GwCmdAction::OpenActive
            } else {
                GwCmdAction::Open(tail.to_string())
            }
        }
        _ => return Err("Usage: /gw [reload|status|chats|open <cid>|save|config]".to_string()),
    };
    Ok(SlashCommand::Gw(action))
}

fn parse_gemini_web_config(rest: &str) -> Result<SlashCommand, String> {
    if rest.is_empty() {
        return Ok(SlashCommand::GeminiWebConfig(GeminiWebConfigAction::Show));
    }
    let (head, tail) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    let action = match head.to_ascii_lowercase().as_str() {
        "url" => {
            if tail.is_empty() {
                return Err("Usage: /gemini-web-config url <u>".to_string());
            }
            GeminiWebConfigAction::Url(tail.to_string())
        }
        "system" => {
            let v = parse_on_off(tail)
                .ok_or_else(|| "Usage: /gemini-web-config system <on|off>".to_string())?;
            GeminiWebConfigAction::System(v)
        }
        "project" => {
            let v = parse_on_off(tail)
                .ok_or_else(|| "Usage: /gemini-web-config project <on|off>".to_string())?;
            GeminiWebConfigAction::Project(v)
        }
        "custom" => GeminiWebConfigAction::Custom(tail.to_string()),
        "timeout" => {
            let ms = tail
                .parse::<u64>()
                .map_err(|_| "Usage: /gemini-web-config timeout <ms>".to_string())?;
            GeminiWebConfigAction::TimeoutMs(ms.max(GEMINI_WEB_MIN_TIMEOUT_MS))
        }
        _ => {
            return Err(
                "Usage: /gemini-web-config [url <u>|system on|off|project on|off|custom <text>|timeout <ms>]"
                    .to_string(),
            );
        }
    };
    Ok(SlashCommand::GeminiWebConfig(action))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(input: &str) -> SlashCommand {
        parse_slash_command(input, &[])
            .expect("expected slash command")
            .expect("expected ok")
    }

    #[test]
    fn catalog_has_all_30_commands_and_autocomplete_includes_dynamic() {
        assert_eq!(SLASH_COMMAND_SPECS.len(), 30);
        let dyn_cmds = vec!["/custom-acp".to_string()];
        let all = autocomplete_slash_commands("/", &dyn_cmds);
        assert_eq!(all.len(), 31);
        assert!(all.iter().any(|(u, _)| u == "/custom-acp"));
        assert!(all.iter().any(|(u, _)| u == "/trash"));
        assert!(all.iter().any(|(u, _)| u == "/usage"));
        assert!(all.iter().any(|(u, _)| u == "/stop"));
        assert!(all.iter().any(|(u, _)| u == "/undo"));
        assert!(all.iter().any(|(u, _)| u == "/redo"));

        let filtered = autocomplete_slash_commands("/sw", &dyn_cmds);
        assert_eq!(filtered.len(), 2);
        assert!(autocomplete_slash_commands("/switch foo", &dyn_cmds).is_empty());
        assert_eq!(autocomplete_slash_commands("/us", &dyn_cmds).len(), 1);
    }

    #[test]
    fn filesystem_paths_are_not_parsed_as_commands() {
        assert_eq!(parse_slash_command("/tmp/image.png", &[]), None);
        assert_eq!(parse_slash_command("/home/user/foo.rs", &[]), None);
        assert_eq!(parse_slash_command("//comment", &[]), None);
        assert_eq!(parse_slash_command("plain text", &[]), None);
    }

    #[test]
    fn parses_all_23_commands_and_defaults() {
        assert_eq!(p("/agy"), SlashCommand::Agy(AgyCmdAction::Status));
        assert_eq!(
            p("/agy mode plan"),
            SlashCommand::Agy(AgyCmdAction::Mode(PermissionMode::Plan))
        );
        assert_eq!(p("/sessions"), SlashCommand::Sessions(None));
        assert_eq!(
            p("/sessions workspace setup"),
            SlashCommand::Sessions(Some(WorkspaceActionRequest::Save { name: None }))
        );
        assert_eq!(
            p("/sessions workspace save feat-1"),
            SlashCommand::Sessions(Some(WorkspaceActionRequest::Save {
                name: Some("feat-1".into())
            }))
        );
        assert_eq!(
            p("/sessions workspace restore feat-1"),
            SlashCommand::Sessions(Some(WorkspaceActionRequest::Restore {
                name: Some("feat-1".into())
            }))
        );
        assert_eq!(
            p("/sessions workspace clear"),
            SlashCommand::Sessions(Some(WorkspaceActionRequest::Clear))
        );
        assert_eq!(
            p("/sessions workspace status"),
            SlashCommand::Sessions(Some(WorkspaceActionRequest::Status))
        );
        assert_eq!(
            p("/switch alpha"),
            SlashCommand::Switch {
                query: "alpha".into()
            }
        );
        assert_eq!(
            p("/models carbon"),
            SlashCommand::Models {
                query: "carbon".into()
            }
        );
        assert_eq!(p("/effort"), SlashCommand::Effort(None));
        assert_eq!(
            p("/effort high"),
            SlashCommand::Effort(Some(EffortLevel::High))
        );
        assert_eq!(p("/margin"), SlashCommand::Margin(MarginCmdAction::Toggle));
        assert_eq!(
            p("/margin focus"),
            SlashCommand::Margin(MarginCmdAction::Focus)
        );
        assert_eq!(p("/keys"), SlashCommand::Keys(KeysCmdAction::Open));
        assert_eq!(p("/keys pin"), SlashCommand::Keys(KeysCmdAction::Pin));
        assert_eq!(p("/btw"), SlashCommand::Btw { question: None });
        assert_eq!(
            p("/btw why?"),
            SlashCommand::Btw {
                question: Some("why?".into())
            }
        );
        assert_eq!(p("/mode"), SlashCommand::Mode(ModeCmdAction::Status));
        assert!(parse_slash_command("/mode lock", &[]).unwrap().is_err());
        assert!(parse_slash_command("/mode unlock", &[]).unwrap().is_err());
        assert_eq!(
            p("/mode auto"),
            SlashCommand::Mode(ModeCmdAction::Set(PermissionMode::Auto))
        );
        assert_eq!(
            p("/autocompact"),
            SlashCommand::AutoCompact(AutoCompactCmdAction::Status)
        );
        assert_eq!(
            p("/autocompact on"),
            SlashCommand::AutoCompact(AutoCompactCmdAction::SetEnabled(true))
        );
        assert_eq!(
            p("/autocompact off"),
            SlashCommand::AutoCompact(AutoCompactCmdAction::SetEnabled(false))
        );
        assert_eq!(p("/compact"), SlashCommand::Compact);
        assert_eq!(
            p("/swarm fix bug"),
            SlashCommand::Orchestrator {
                kind: OrchestratorKind::Swarm,
                task: "fix bug".into()
            }
        );
        assert_eq!(
            p("/boost ship it"),
            SlashCommand::Orchestrator {
                kind: OrchestratorKind::Boost,
                task: "ship it".into()
            }
        );
        assert_eq!(
            p("/teamwork audit"),
            SlashCommand::Orchestrator {
                kind: OrchestratorKind::Teamwork,
                task: "audit".into()
            }
        );
        assert_eq!(
            p("/details"),
            SlashCommand::Details(DetailsCmdAction::Toggle)
        );
        assert_eq!(
            p("/details expand"),
            SlashCommand::Details(DetailsCmdAction::ExpandAll)
        );
        assert_eq!(p("/attach"), SlashCommand::Attach(AttachCmd::List));
        assert_eq!(
            p("/attach /tmp/a.png"),
            SlashCommand::Attach(AttachCmd::QueuePath("/tmp/a.png".into()))
        );
        assert_eq!(
            p("/attach remove 2"),
            SlashCommand::Attach(AttachCmd::Remove(Some(2)))
        );
        assert_eq!(
            p("/attach send caption here"),
            SlashCommand::Attach(AttachCmd::Send {
                caption: Some("caption here".into())
            })
        );
        assert_eq!(p("/attach clear"), SlashCommand::Attach(AttachCmd::Clear));
        assert_eq!(p("/attachments"), SlashCommand::Attach(AttachCmd::List));
        assert_eq!(p("/clip"), SlashCommand::Clip(ClipTarget::LastReply));
        assert_eq!(
            p("/clip code"),
            SlashCommand::Clip(ClipTarget::CodeBlock(None))
        );
        assert_eq!(
            p("/clip 3"),
            SlashCommand::Clip(ClipTarget::CodeBlock(Some(3)))
        );
        assert_eq!(p("/view"), SlashCommand::View(None));
        assert_eq!(p("/view 2"), SlashCommand::View(Some(2)));
        assert_eq!(p("/gw"), SlashCommand::Gw(GwCmdAction::Status));
        assert_eq!(
            p("/gw open c-123"),
            SlashCommand::Gw(GwCmdAction::Open("c-123".into()))
        );
        assert_eq!(
            p("/gemini-web-config"),
            SlashCommand::GeminiWebConfig(GeminiWebConfigAction::Show)
        );
        assert_eq!(
            p("/gemini-web-config system on"),
            SlashCommand::GeminiWebConfig(GeminiWebConfigAction::System(true))
        );
        assert_eq!(p("/gemini-web-status"), SlashCommand::GeminiWebStatus);
    }

    #[test]
    fn clamps_thresholds_rejects_empty_orchestrator_and_forwards_dynamic() {
        assert_eq!(
            p("/autocompact 9999999"),
            SlashCommand::AutoCompact(AutoCompactCmdAction::SetThreshold(950_000))
        );
        assert_eq!(
            p("/autocompact 10"),
            SlashCommand::AutoCompact(AutoCompactCmdAction::SetThreshold(50_000))
        );
        assert_eq!(
            p("/gemini-web-config timeout 100"),
            SlashCommand::GeminiWebConfig(GeminiWebConfigAction::TimeoutMs(5_000))
        );
        assert!(parse_slash_command("/swarm", &[]).unwrap().is_err());
        assert!(parse_slash_command("/boost   ", &[]).unwrap().is_err());
        assert!(parse_slash_command("/teamwork", &[]).unwrap().is_err());

        let dyn_cmds = vec!["my-plugin".to_string()];
        assert_eq!(
            parse_slash_command("/my-plugin arg1", &dyn_cmds),
            Some(Ok(SlashCommand::DynamicAcp {
                raw: "/my-plugin arg1".into()
            }))
        );
        assert!(parse_slash_command("/nope", &dyn_cmds).unwrap().is_err());
    }

    #[test]
    fn only_attach_send_drains_attachments() {
        let non_draining = [
            p("/agy"),
            p("/sessions"),
            p("/switch x"),
            p("/models x"),
            p("/effort low"),
            p("/margin"),
            p("/keys"),
            p("/btw hi"),
            p("/mode auto"),
            p("/autocompact on"),
            p("/compact"),
            p("/swarm task"),
            p("/boost task"),
            p("/teamwork task"),
            p("/details toggle"),
            p("/attach"),
            p("/attach /tmp/a.png"),
            p("/attach clear"),
            p("/attach remove 1"),
            p("/attachments"),
            p("/clip last"),
            p("/view 1"),
            p("/gw status"),
            p("/gemini-web-config"),
            p("/gemini-web-status"),
            p("/queue edit"),
            p("/queue drop"),
            p("/queue clear"),
        ];
        for cmd in &non_draining {
            assert!(
                !command_drains_attachments(cmd),
                "command {cmd:?} must NEVER drain queued attachments"
            );
        }
        assert!(command_drains_attachments(&p("/attach send hello")));
    }

    #[test]
    fn core_pi_commands_new_validation_aliases_and_composer_autocomplete() {
        assert_eq!(SLASH_COMMAND_SPECS.len(), 30);
        assert_eq!(p("/queue"), SlashCommand::Queue(QueueCmdAction::Edit));
        assert_eq!(p("/queue edit"), SlashCommand::Queue(QueueCmdAction::Edit));
        assert_eq!(p("/queue pop"), SlashCommand::Queue(QueueCmdAction::Edit));
        assert_eq!(p("/queue drop"), SlashCommand::Queue(QueueCmdAction::Drop));
        assert_eq!(p("/queue remove"), SlashCommand::Queue(QueueCmdAction::Drop));
        assert_eq!(p("/queue cancel"), SlashCommand::Queue(QueueCmdAction::Drop));
        assert_eq!(p("/queue clear"), SlashCommand::Queue(QueueCmdAction::Clear));
        assert_eq!(p("/queue all"), SlashCommand::Queue(QueueCmdAction::Clear));
        assert_eq!(
            parse_slash_command("/queue bogus", &[]),
            Some(Err("Usage: /queue [edit|drop|clear]".to_string()))
        );
        assert_eq!(p("/stop"), SlashCommand::CancelTurn);
        assert_eq!(p("/cancel"), SlashCommand::CancelTurn);
        assert_eq!(p("/STOP"), SlashCommand::CancelTurn);
        assert_eq!(
            autocomplete_composer_slash_commands("/sto", &[])
                .first()
                .map(|(u, _)| u.as_str()),
            Some("/stop")
        );
        assert_eq!(
            autocomplete_composer_slash_commands("/can", &[])
                .first()
                .map(|(u, _)| u.as_str()),
            Some("/cancel")
        );
        assert_eq!(p("/usage"), SlashCommand::Usage);
        assert_eq!(
            p("/model gem"),
            SlashCommand::Models {
                query: "gem".into()
            }
        );
        assert_eq!(
            parse_slash_command("/new -w", &[]),
            Some(Err("Usage: /new [path] [-w <slug>]".to_string()))
        );
        assert_eq!(
            parse_slash_command("/new -w -x", &[]),
            Some(Err("Usage: /new [path] [-w <slug>]".to_string()))
        );
        assert_eq!(
            p("/new ./sub -w feat"),
            SlashCommand::NewSession {
                path: Some("./sub".into()),
                worktree_slug: Some("feat".into()),
            }
        );
        assert_eq!(p("/clear"), SlashCommand::ClearSession);
        assert_eq!(p("/q"), SlashCommand::Quit);
        assert_eq!(p("/quit"), SlashCommand::Quit);
        assert_eq!(p("/exit"), SlashCommand::Quit);
        let q_matches = autocomplete_composer_slash_commands("/q", &[]);
        assert_eq!(q_matches.len(), 2);
        assert_eq!(q_matches[0].0, "/quit");
        assert_eq!(q_matches[1].0, "/queue [edit|drop|clear]");
        assert_eq!(p("/help"), SlashCommand::Keys(KeysCmdAction::Open));
        assert_eq!(p("/hotkeys"), SlashCommand::Keys(KeysCmdAction::Open));
        assert_eq!(p("/rename"), SlashCommand::Rename { title: None });
        assert_eq!(
            p("/rename Demo"),
            SlashCommand::Rename {
                title: Some("Demo".into())
            }
        );
        assert!(matches!(parse_slash_command("/archive", &[]), Some(Err(_))));
        assert_eq!(p("/close"), SlashCommand::CloseActive);
        assert_eq!(p("/delete"), SlashCommand::DeleteActive);
        assert_eq!(p("/trash"), SlashCommand::Trash);
        assert_eq!(p("/fork"), SlashCommand::ForkActive);
        assert_eq!(p("/copy"), SlashCommand::Clip(ClipTarget::LastReply));
        assert_eq!(p("/resume"), SlashCommand::Sessions(None));
        assert_eq!(p("/reload"), SlashCommand::Reload);
        assert_eq!(
            p("/details open"),
            SlashCommand::Details(DetailsCmdAction::ExpandAll)
        );
        assert_eq!(
            p("/details close"),
            SlashCommand::Details(DetailsCmdAction::CollapseAll)
        );
        assert_eq!(
            p("/details latest"),
            SlashCommand::Details(DetailsCmdAction::Toggle)
        );
        assert_eq!(p("/clip latest"), SlashCommand::Clip(ClipTarget::LastReply));
        assert_eq!(p("/view open"), SlashCommand::View(None));
        assert_eq!(p("/view latest"), SlashCommand::View(None));
        assert_eq!(p("/gw sync"), SlashCommand::Gw(GwCmdAction::Reload));
        assert_eq!(p("/gw open"), SlashCommand::Gw(GwCmdAction::OpenActive));

        assert_eq!(parse_slash_command("/tmp/image.png", &[]), None);
        assert!(autocomplete_composer_slash_commands("/tmp/image.png", &[]).is_empty());

        let mod_matches = autocomplete_composer_slash_commands("/mod", &[]);
        assert_eq!(
            mod_matches.first().map(|(u, _)| u.as_str()),
            Some("/model [query]")
        );
        let dyn_cmds = vec!["/model".to_string(), "/custom-acp".to_string()];
        let all = autocomplete_composer_slash_commands("/", &dyn_cmds);
        assert_eq!(
            all.iter()
                .filter(|(u, _)| u.starts_with("/model ") || u == "/model")
                .count(),
            1
        );
        assert!(all.iter().any(|(u, _)| u == "/custom-acp"));
    }
}

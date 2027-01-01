pub use agy_protocol::session::MAX_VISIBLE_TOASTS;
use agy_protocol::session::{
    CasOutcome, DialogRequest, ElicitFieldKind, ElicitationReplyAction, ElicitationReplyRequest,
    ElicitationRequest, ToastAction, ToastEvent, ToastRecord, ToastSeverity,
    matches_simple_pattern,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};

pub const MAX_INBOX_ITEMS: usize = 200;
pub const MAX_RESOLVED_DEDUPE_KEYS: usize = 512;
pub const MAX_RESOLVED_CAS_ENTRIES: usize = 256;
pub const RESOLVED_CAS_TTL_MS: u64 = 300_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastSideEffect {
    UndoArchive {
        session_id: String,
    },
    UndoDelete {
        session_id: String,
    },
    DialogReply {
        request_id: String,
        choice: String,
    },
    ElicitationReply {
        request_id: String,
        action: ElicitationReplyAction,
    },
}

#[derive(Debug, Clone)]
struct DialogEntry {
    request: DialogRequest,
    resolved: bool,
    resolved_at_ms: Option<u64>,
    choice: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UndoKind {
    Close,
    Delete,
}

#[derive(Debug, Clone)]
struct UndoEntry {
    toast_id: String,
    session_id: String,
    kind: UndoKind,
    expires_at_ms: u64,
    used: bool,
    resolved_at_ms: Option<u64>,
}

#[derive(Debug, Clone)]
struct ElicitationEntry {
    request: ElicitationRequest,
    resolved: bool,
    resolved_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct ToastEngine {
    pub active: Vec<ToastRecord>,
    pub inbox: Vec<ToastRecord>,
    dialogs: HashMap<String, DialogEntry>,
    undos: HashMap<String, UndoEntry>,
    elicitations: HashMap<String, ElicitationEntry>,
    resolved_dedupe_keys: HashSet<String>,
    resolved_dedupe_order: VecDeque<String>,
}

impl ToastEngine {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert_resolved_dedupe(&mut self, key: String) {
        if self.resolved_dedupe_keys.contains(&key) {
            return;
        }
        while self.resolved_dedupe_keys.len() >= MAX_RESOLVED_DEDUPE_KEYS {
            if let Some(old) = self.resolved_dedupe_order.pop_front() {
                self.resolved_dedupe_keys.remove(&old);
            } else {
                break;
            }
        }
        self.resolved_dedupe_order.push_back(key.clone());
        self.resolved_dedupe_keys.insert(key);
    }

    fn remove_resolved_dedupe(&mut self, key: &str) {
        if self.resolved_dedupe_keys.remove(key) {
            self.resolved_dedupe_order.retain(|k| k != key);
        }
    }

    fn prune_expired_active(&mut self, now_ms: u64) {
        if now_ms == 0 {
            return;
        }
        let mut expired_ids = Vec::new();
        self.active.retain(|r| {
            let has_undo = r.actions.iter().any(|a| a.undo_token.is_some());
            if !has_undo && r.expires_at_ms.is_some_and(|exp| now_ms > exp) {
                expired_ids.push(r.id.clone());
                false
            } else {
                true
            }
        });
        for tid in expired_ids {
            if let Some(rec) = self.inbox.iter_mut().find(|r| r.id == tid) {
                rec.resolved = true;
                rec.updated_at_ms = now_ms;
            }
        }
    }

    pub fn prune(&mut self, now_ms: u64) {
        self.prune_expired_active(now_ms);
        self.dialogs.retain(|_, d| {
            !d.resolved
                || d.resolved_at_ms
                    .is_some_and(|at| now_ms.saturating_sub(at) <= RESOLVED_CAS_TTL_MS)
        });
        let mut resolved_dialogs: Vec<(u64, String)> = self
            .dialogs
            .iter()
            .filter(|(_, d)| d.resolved)
            .map(|(k, d)| (d.resolved_at_ms.unwrap_or(0), k.clone()))
            .collect();
        if resolved_dialogs.len() > MAX_RESOLVED_CAS_ENTRIES {
            resolved_dialogs.sort_by_key(|(at, _)| *at);
            let drop_n = resolved_dialogs.len() - MAX_RESOLVED_CAS_ENTRIES;
            for (_, k) in resolved_dialogs.into_iter().take(drop_n) {
                self.dialogs.remove(&k);
            }
        }

        self.elicitations.retain(|_, e| {
            !e.resolved
                || e.resolved_at_ms
                    .is_some_and(|at| now_ms.saturating_sub(at) <= RESOLVED_CAS_TTL_MS)
        });
        let mut resolved_elicits: Vec<(u64, String)> = self
            .elicitations
            .iter()
            .filter(|(_, e)| e.resolved)
            .map(|(k, e)| (e.resolved_at_ms.unwrap_or(0), k.clone()))
            .collect();
        if resolved_elicits.len() > MAX_RESOLVED_CAS_ENTRIES {
            resolved_elicits.sort_by_key(|(at, _)| *at);
            let drop_n = resolved_elicits.len() - MAX_RESOLVED_CAS_ENTRIES;
            for (_, k) in resolved_elicits.into_iter().take(drop_n) {
                self.elicitations.remove(&k);
            }
        }

        self.undos.retain(|_, u| {
            let expired = now_ms > u.expires_at_ms;
            if !u.used && !expired {
                return true;
            }
            let stamp = u.resolved_at_ms.unwrap_or(u.expires_at_ms);
            now_ms.saturating_sub(stamp) <= RESOLVED_CAS_TTL_MS
        });
        let mut stale_undos: Vec<(u64, String)> = self
            .undos
            .iter()
            .filter(|(_, u)| u.used || now_ms > u.expires_at_ms)
            .map(|(k, u)| (u.resolved_at_ms.unwrap_or(u.expires_at_ms), k.clone()))
            .collect();
        if stale_undos.len() > MAX_RESOLVED_CAS_ENTRIES {
            stale_undos.sort_by_key(|(at, _)| *at);
            let drop_n = stale_undos.len() - MAX_RESOLVED_CAS_ENTRIES;
            for (_, k) in stale_undos.into_iter().take(drop_n) {
                self.undos.remove(&k);
            }
        }
    }

    fn push_inbox(&mut self, rec: ToastRecord) {
        if let Some(i) = self.inbox.iter().position(|r| r.id == rec.id) {
            self.inbox[i] = rec;
        } else {
            self.inbox.insert(0, rec);
            self.inbox.truncate(MAX_INBOX_ITEMS);
        }
    }

    fn mark_resolved(&mut self, toast_id: &str, now_ms: u64) {
        if let Some(i) = self.active.iter().position(|r| r.id == toast_id) {
            let mut r = self.active.remove(i);
            r.resolved = true;
            r.updated_at_ms = now_ms;
            if let Some(ref dk) = r.dedupe_key {
                self.insert_resolved_dedupe(dk.clone());
            }
            self.push_inbox(r);
        }
        if let Some(r) = self.inbox.iter_mut().find(|r| r.id == toast_id) {
            r.resolved = true;
            r.updated_at_ms = now_ms;
            let dk_opt = r.dedupe_key.clone();
            if let Some(dk) = dk_opt {
                self.insert_resolved_dedupe(dk);
            }
        }
        self.prune(now_ms);
    }

    pub fn restore_persisted_inbox(&mut self, mut records: Vec<ToastRecord>) {
        records.truncate(MAX_INBOX_ITEMS);
        self.active.clear();
        self.resolved_dedupe_keys.clear();
        self.resolved_dedupe_order.clear();
        for rec in &mut records {
            let ephemeral = rec
                .actions
                .iter()
                .any(|a| a.dialog_request_id.is_some() || a.undo_token.is_some())
                || rec.dedupe_key.as_deref().is_some_and(|k| {
                    k.starts_with("elicit:") || k.starts_with("dialog:") || k.starts_with("undo:")
                });
            if ephemeral {
                rec.resolved = true;
            }
            if rec.resolved
                && let Some(ref dk) = rec.dedupe_key
            {
                self.insert_resolved_dedupe(dk.clone());
            }
        }
        self.inbox = records;
    }

    pub fn abort_session_dialogs(
        &mut self,
        session_id: &str,
        now_ms: u64,
    ) -> Vec<(String, ToastEvent)> {
        let mut to_abort = Vec::new();
        for (req_id, entry) in &mut self.dialogs {
            if !entry.resolved && entry.request.session_id == session_id {
                entry.resolved = true;
                entry.resolved_at_ms = Some(now_ms);
                entry.choice = Some("cancelled".to_string());
                to_abort.push((req_id.clone(), entry.request.toast_id.clone()));
            }
        }
        let mut out = Vec::with_capacity(to_abort.len());
        for (req_id, tid) in to_abort {
            self.mark_resolved(&tid, now_ms);
            out.push((
                req_id,
                ToastEvent::Resolve {
                    toast_id: tid,
                    by_action: Some("cancelled".to_string()),
                },
            ));
        }
        self.prune(now_ms);
        out
    }

    pub fn abort_session_elicitations(
        &mut self,
        session_id: &str,
        now_ms: u64,
    ) -> Vec<(String, ToastEvent)> {
        let mut to_abort = Vec::new();
        for (req_id, entry) in &mut self.elicitations {
            if !entry.resolved && entry.request.session_id == session_id {
                entry.resolved = true;
                entry.resolved_at_ms = Some(now_ms);
                to_abort.push((req_id.clone(), entry.request.toast_id.clone()));
            }
        }
        let mut out = Vec::with_capacity(to_abort.len());
        for (req_id, tid) in to_abort {
            self.mark_resolved(&tid, now_ms);
            out.push((
                req_id,
                ToastEvent::Resolve {
                    toast_id: tid,
                    by_action: Some("cancelled".to_string()),
                },
            ));
        }
        self.prune(now_ms);
        out
    }

    pub fn upsert(&mut self, mut record: ToastRecord) -> ToastEvent {
        self.prune_expired_active(record.updated_at_ms);
        if let Some(ref dk) = record.dedupe_key
            && self.resolved_dedupe_keys.contains(dk)
        {
            record.resolved = true;
            return ToastEvent::Upsert { record };
        }
        let pos = record
            .dedupe_key
            .as_deref()
            .and_then(|dk| {
                self.active
                    .iter()
                    .position(|r| r.dedupe_key.as_deref() == Some(dk))
            })
            .or_else(|| self.active.iter().position(|r| r.id == record.id));
        if let Some(i) = pos {
            let p = &mut self.active[i];
            record.id = p.id.clone();
            record.created_at_ms = p.created_at_ms;
            record.repeat_count = p.repeat_count.saturating_add(1).max(record.repeat_count);
            *p = record.clone();
        } else {
            if record.repeat_count == 0 {
                record.repeat_count = 1;
            }
            if !record.resolved {
                self.active.push(record.clone());
            }
        }
        self.push_inbox(record.clone());
        ToastEvent::Upsert { record }
    }

    pub fn apply(&mut self, event: ToastEvent, now_ms: u64) {
        match event {
            ToastEvent::Upsert { record } => {
                let _ = self.upsert(record);
            }
            ToastEvent::Resolve { toast_id, .. } => {
                self.mark_resolved(&toast_id, now_ms);
            }
            ToastEvent::Snapshot { active, inbox } => {
                self.active = active;
                self.inbox = inbox;
                self.inbox.truncate(MAX_INBOX_ITEMS);
            }
        }
    }

    pub fn register_dialog(&mut self, dialog: DialogRequest, now_ms: u64) -> ToastEvent {
        let actions = dialog
            .options
            .iter()
            .enumerate()
            .map(|(i, label)| ToastAction {
                id: format!("opt_{i}"),
                label: label.clone(),
                hotkey_hint: match i {
                    0 => Some("alt+a".into()),
                    1 => Some("alt+d".into()),
                    _ => None,
                },
                dialog_request_id: Some(dialog.request_id.clone()),
                undo_token: None,
            })
            .collect();
        let dedupe = format!("dialog:{}", dialog.request_id);
        self.prune(now_ms);
        self.remove_resolved_dedupe(&dedupe);
        self.dialogs.insert(
            dialog.request_id.clone(),
            DialogEntry {
                request: dialog.clone(),
                resolved: false,
                resolved_at_ms: None,
                choice: None,
            },
        );
        self.upsert(ToastRecord {
            id: dialog.toast_id,
            dedupe_key: Some(dedupe),
            session_id: Some(dialog.session_id),
            severity: ToastSeverity::ActionRequired,
            title: dialog.title,
            body: dialog.prompt,
            progress_pct: None,
            repeat_count: 1,
            actions,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            expires_at_ms: None,
            resolved: false,
        })
    }

    pub fn register_elicitation(
        &mut self,
        elicitation: ElicitationRequest,
        now_ms: u64,
    ) -> ToastEvent {
        let dedupe = format!("elicit:{}", elicitation.request_id);
        self.prune(now_ms);
        self.remove_resolved_dedupe(&dedupe);
        let actions = vec![
            ToastAction {
                id: "elicit_accept".into(),
                label: "Accept".into(),
                hotkey_hint: Some("alt+a".into()),
                dialog_request_id: None,
                undo_token: None,
            },
            ToastAction {
                id: "elicit_decline".into(),
                label: "Decline".into(),
                hotkey_hint: Some("alt+d".into()),
                dialog_request_id: None,
                undo_token: None,
            },
        ];
        self.elicitations.insert(
            elicitation.request_id.clone(),
            ElicitationEntry {
                request: elicitation.clone(),
                resolved: false,
                resolved_at_ms: None,
            },
        );
        self.upsert(ToastRecord {
            id: elicitation.toast_id,
            dedupe_key: Some(dedupe),
            session_id: Some(elicitation.session_id),
            severity: ToastSeverity::ActionRequired,
            title: elicitation.title,
            body: elicitation.message,
            progress_pct: None,
            repeat_count: 1,
            actions,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            expires_at_ms: None,
            resolved: false,
        })
    }

    pub fn validate_elicitation_reply(
        &self,
        request_id: &str,
        reply: &ElicitationReplyRequest,
    ) -> Result<(), String> {
        if !matches!(reply.action, ElicitationReplyAction::Accept) {
            return Ok(());
        }
        let Some(entry) = self.elicitations.get(request_id) else {
            return Ok(());
        };
        for f in &entry.request.fields {
            let val = reply.values.get(&f.name);
            let missing = matches!(val, None | Some(Value::Null))
                || matches!(
                    (&f.kind, val),
                    (ElicitFieldKind::Text { .. }, Some(Value::String(s))) if s.is_empty()
                );
            if missing {
                if f.required {
                    return Err(format!("missing required field '{}'", f.name));
                }
                continue;
            }
            let v = val.unwrap();
            match &f.kind {
                ElicitFieldKind::Text { max_len, pattern } => {
                    let s = v
                        .as_str()
                        .ok_or_else(|| format!("field '{}' must be a string", f.name))?;
                    if let Some(m) = max_len
                        && s.chars().count() > *m
                    {
                        return Err(format!("field '{}' exceeds max_len {m}", f.name));
                    }
                    if let Some(pat) = pattern
                        && !pat.is_empty()
                        && !matches_simple_pattern(s, pat)
                    {
                        return Err(format!("field '{}' fails pattern '{pat}'", f.name));
                    }
                }
                ElicitFieldKind::Number => {
                    if v.as_f64().is_none() {
                        return Err(format!("field '{}' must be a number", f.name));
                    }
                }
                ElicitFieldKind::Boolean => {
                    if v.as_bool().is_none() {
                        return Err(format!("field '{}' must be a boolean", f.name));
                    }
                }
                ElicitFieldKind::Enum { options, multi } => {
                    if *multi {
                        let arr = v
                            .as_array()
                            .ok_or_else(|| format!("field '{}' must be an array", f.name))?;
                        if f.required && arr.is_empty() {
                            return Err(format!("missing required field '{}'", f.name));
                        }
                        for el in arr {
                            let ch = el.as_str().ok_or_else(|| {
                                format!("field '{}' elements must be strings", f.name)
                            })?;
                            if !options.iter().any(|o| o == ch) {
                                return Err(format!("field '{}' invalid option '{ch}'", f.name));
                            }
                        }
                    } else {
                        let ch = v
                            .as_str()
                            .ok_or_else(|| format!("field '{}' must be a string", f.name))?;
                        if !options.iter().any(|o| o == ch) {
                            return Err(format!("field '{}' invalid option '{ch}'", f.name));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn resolve_elicitation(
        &mut self,
        request_id: &str,
        reply: &ElicitationReplyRequest,
        now_ms: u64,
    ) -> (CasOutcome, Option<ToastEvent>) {
        let Some(entry) = self.elicitations.get_mut(request_id) else {
            return (CasOutcome::Gone, None);
        };
        if entry.resolved {
            return (CasOutcome::Conflict, None);
        }
        entry.resolved = true;
        entry.resolved_at_ms = Some(now_ms);
        let tid = entry.request.toast_id.clone();
        self.mark_resolved(&tid, now_ms);
        let label = match reply.action {
            ElicitationReplyAction::Accept => "accept",
            ElicitationReplyAction::Decline => "decline",
            ElicitationReplyAction::Cancel => "cancel",
        };
        (
            CasOutcome::Applied,
            Some(ToastEvent::Resolve {
                toast_id: tid,
                by_action: Some(label.into()),
            }),
        )
    }

    pub fn register_undo_archive(
        &mut self,
        session_id: &str,
        session_title: &str,
        undo_token: &str,
        ttl_ms: u64,
        now_ms: u64,
    ) -> ToastEvent {
        self.register_undo_kind(
            UndoKind::Close,
            "Session closed",
            session_id,
            session_title,
            undo_token,
            ttl_ms,
            now_ms,
        )
    }

    pub fn register_undo_delete(
        &mut self,
        session_id: &str,
        session_title: &str,
        undo_token: &str,
        ttl_ms: u64,
        now_ms: u64,
    ) -> ToastEvent {
        self.register_undo_kind(
            UndoKind::Delete,
            "Moved to trash",
            session_id,
            session_title,
            undo_token,
            ttl_ms,
            now_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn register_undo_kind(
        &mut self,
        kind: UndoKind,
        title: &str,
        session_id: &str,
        session_title: &str,
        undo_token: &str,
        ttl_ms: u64,
        now_ms: u64,
    ) -> ToastEvent {
        let (toast_id, exp) = (format!("undo:{undo_token}"), now_ms.saturating_add(ttl_ms));
        let dedupe = format!("undo:{undo_token}");
        self.prune(now_ms);
        self.remove_resolved_dedupe(&dedupe);
        self.undos.insert(
            undo_token.into(),
            UndoEntry {
                toast_id: toast_id.clone(),
                session_id: session_id.into(),
                kind,
                expires_at_ms: exp,
                used: false,
                resolved_at_ms: None,
            },
        );
        self.upsert(ToastRecord {
            id: toast_id,
            dedupe_key: Some(dedupe),
            session_id: Some(session_id.into()),
            severity: ToastSeverity::Info,
            title: title.into(),
            body: session_title.into(),
            progress_pct: None,
            repeat_count: 1,
            actions: vec![ToastAction {
                id: "undo".into(),
                label: "Undo".into(),
                hotkey_hint: Some("alt+z".into()),
                dialog_request_id: None,
                undo_token: Some(undo_token.into()),
            }],
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            expires_at_ms: Some(exp),
            resolved: false,
        })
    }

    pub fn dialog_has_option(&self, request_id: &str, choice: &str) -> bool {
        self.dialogs.get(request_id).is_some_and(|e| {
            e.request
                .options
                .iter()
                .any(|opt| opt.eq_ignore_ascii_case(choice.trim()))
        })
    }

    pub fn resolve_dialog(
        &mut self,
        request_id: &str,
        choice: &str,
        now_ms: u64,
    ) -> (CasOutcome, Option<ToastEvent>) {
        let Some(e) = self.dialogs.get_mut(request_id) else {
            return (CasOutcome::Gone, None);
        };
        if e.resolved {
            return (CasOutcome::Conflict, None);
        }
        e.resolved = true;
        e.resolved_at_ms = Some(now_ms);
        e.choice = Some(choice.into());
        let tid = e.request.toast_id.clone();
        self.mark_resolved(&tid, now_ms);
        (
            CasOutcome::Applied,
            Some(ToastEvent::Resolve {
                toast_id: tid,
                by_action: Some(choice.into()),
            }),
        )
    }

    fn resolve_undo(
        &mut self,
        expected_toast_id: &str,
        tok: &str,
        action_id: &str,
        now_ms: u64,
    ) -> (CasOutcome, Option<ToastEvent>, Option<ToastSideEffect>) {
        let Some(e) = self.undos.get_mut(tok) else {
            return (CasOutcome::Gone, None, None);
        };
        if e.toast_id != expected_toast_id || e.used {
            return (CasOutcome::Conflict, None, None);
        }
        if now_ms > e.expires_at_ms {
            e.resolved_at_ms.get_or_insert(now_ms);
            let tid = e.toast_id.clone();
            self.mark_resolved(&tid, now_ms);
            return (
                CasOutcome::Gone,
                Some(ToastEvent::Resolve {
                    toast_id: tid,
                    by_action: None,
                }),
                None,
            );
        }
        e.used = true;
        e.resolved_at_ms = Some(now_ms);
        let (tid, sid, kind) = (e.toast_id.clone(), e.session_id.clone(), e.kind);
        self.mark_resolved(&tid, now_ms);
        let side = match kind {
            UndoKind::Close => ToastSideEffect::UndoArchive { session_id: sid },
            UndoKind::Delete => ToastSideEffect::UndoDelete { session_id: sid },
        };
        (
            CasOutcome::Applied,
            Some(ToastEvent::Resolve {
                toast_id: tid,
                by_action: Some(action_id.into()),
            }),
            Some(side),
        )
    }

    pub fn resolve_toast_action(
        &mut self,
        toast_id: &str,
        action_id: &str,
        undo_token: Option<&str>,
        now_ms: u64,
    ) -> (CasOutcome, Option<ToastEvent>, Option<ToastSideEffect>) {
        if let Some(tok) = undo_token {
            return self.resolve_undo(toast_id, tok, action_id, now_ms);
        }
        let rec = self
            .active
            .iter()
            .chain(self.inbox.iter())
            .find(|r| r.id == toast_id)
            .cloned();
        if let Some(ref r) = rec
            && let Some(req_id) = r
                .dedupe_key
                .as_deref()
                .and_then(|k| k.strip_prefix("elicit:"))
                .map(str::to_string)
            && matches!(action_id, "elicit_accept" | "elicit_decline")
        {
            let Some(entry) = self.elicitations.get(&req_id) else {
                return (CasOutcome::Gone, None, None);
            };
            if entry.resolved {
                return (CasOutcome::Conflict, None, None);
            };
            let action = if action_id == "elicit_accept" {
                if !entry.request.fields.iter().all(|f| !f.required) {
                    return (CasOutcome::Conflict, None, None);
                }
                ElicitationReplyAction::Accept
            } else {
                ElicitationReplyAction::Decline
            };
            let reply = ElicitationReplyRequest {
                action,
                values: Default::default(),
            };
            let (out, ev) = self.resolve_elicitation(&req_id, &reply, now_ms);
            return (
                out,
                ev,
                Some(ToastSideEffect::ElicitationReply {
                    request_id: req_id,
                    action,
                }),
            );
        }
        let act = rec
            .as_ref()
            .and_then(|r| r.actions.iter().find(|a| a.id == action_id))
            .cloned();
        if let Some(a) = act {
            if let Some(req_id) = a.dialog_request_id {
                let label = a.label.clone();
                let (o, ev) = self.resolve_dialog(&req_id, &label, now_ms);
                let target = if o == CasOutcome::Applied {
                    Some(ToastSideEffect::DialogReply {
                        request_id: req_id,
                        choice: label,
                    })
                } else {
                    None
                };
                return (o, ev, target);
            }
            if let Some(tok) = a.undo_token {
                return self.resolve_undo(toast_id, &tok, action_id, now_ms);
            }
        }
        match rec.map(|r| r.resolved) {
            None => (CasOutcome::Gone, None, None),
            Some(true) => (CasOutcome::Conflict, None, None),
            Some(false) => {
                self.mark_resolved(toast_id, now_ms);
                (
                    CasOutcome::Applied,
                    Some(ToastEvent::Resolve {
                        toast_id: toast_id.into(),
                        by_action: Some(action_id.into()),
                    }),
                    None,
                )
            }
        }
    }

    pub fn active_stack(&self, now_ms: u64) -> Vec<ToastRecord> {
        let mut v: Vec<ToastRecord> = self
            .active
            .iter()
            .filter(|r| !r.resolved && r.expires_at_ms.is_none_or(|e| now_ms <= e))
            .cloned()
            .collect();
        v.sort_by(|a, b| {
            let r = |s: ToastSeverity| match s {
                ToastSeverity::ActionRequired => 0u8,
                ToastSeverity::Error => 1,
                ToastSeverity::Warning => 2,
                ToastSeverity::Success => 3,
                ToastSeverity::Info => 4,
            };
            r(a.severity)
                .cmp(&r(b.severity))
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
        });
        v.truncate(MAX_VISIBLE_TOASTS);
        v
    }

    pub fn inbox(&self) -> Vec<ToastRecord> {
        self.inbox.clone()
    }

    pub fn pending_dialogs(&self) -> Vec<DialogRequest> {
        self.dialogs
            .values()
            .filter(|d| !d.resolved)
            .map(|d| d.request.clone())
            .collect()
    }

    pub fn pending_dialogs_count(&self) -> usize {
        self.dialogs.values().filter(|d| !d.resolved).count()
    }

    pub fn pending_elicitations(&self) -> Vec<ElicitationRequest> {
        self.elicitations
            .values()
            .filter(|e| !e.resolved)
            .map(|e| e.request.clone())
            .collect()
    }

    pub fn pending_elicitations_count(&self) -> usize {
        self.elicitations.values().filter(|e| !e.resolved).count()
    }

    pub fn pending_undos_count(&self, now_ms: u64) -> usize {
        self.undos
            .values()
            .filter(|u| !u.used && now_ms <= u.expires_at_ms)
            .count()
    }

    pub fn has_pending_prompt(&self, session_id: &str) -> bool {
        self.dialogs
            .values()
            .any(|d| !d.resolved && d.request.session_id == session_id)
            || self
                .elicitations
                .values()
                .any(|e| !e.resolved && e.request.session_id == session_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::ElicitField;
    use std::collections::BTreeMap;

    #[test]
    fn cas_cross_route_undo_and_no_resurrection() {
        let mut e = ToastEngine::new();
        e.register_dialog(
            DialogRequest {
                request_id: "r1".into(),
                session_id: "s1".into(),
                toast_id: "t1".into(),
                title: "Perm".into(),
                prompt: "Run?".into(),
                options: vec!["Allow".into(), "Deny".into()],
                created_at_ms: 10,
            },
            10,
        );
        let (out, _, side) = e.resolve_toast_action("t1", "opt_0", None, 20);
        assert_eq!(out, CasOutcome::Applied);
        assert_eq!(
            side,
            Some(ToastSideEffect::DialogReply {
                request_id: "r1".into(),
                choice: "Allow".into()
            })
        );
        assert_eq!(e.resolve_dialog("r1", "Deny", 25).0, CasOutcome::Conflict);
        assert_eq!(e.resolve_dialog("nope", "Allow", 30).0, CasOutcome::Gone);

        e.register_undo_archive("s1", "T", "u1", 1000, 100);
        assert_eq!(
            e.active.last().map(|t| t.title.as_str()),
            Some("Session closed")
        );
        assert_eq!(
            e.resolve_toast_action("undo:u1", "undo", Some("u1"), 500).0,
            CasOutcome::Applied
        );
        assert_eq!(
            e.resolve_toast_action("undo:u1", "undo", Some("u1"), 600).0,
            CasOutcome::Conflict
        );

        let del_ev = e.register_undo_delete("s2", "Deleted Title", "u2", 1000, 700);
        assert!(matches!(
            del_ev,
            ToastEvent::Upsert { ref record }
                if record.title == "Moved to trash" && record.body == "Deleted Title"
        ));
        assert_eq!(
            e.resolve_toast_action("undo:u2", "undo", Some("u2"), 800),
            (
                CasOutcome::Applied,
                Some(ToastEvent::Resolve {
                    toast_id: "undo:u2".into(),
                    by_action: Some("undo".into()),
                }),
                Some(ToastSideEffect::UndoDelete {
                    session_id: "s2".into(),
                }),
            )
        );
    }

    #[test]
    fn elicitation_validation_cas_and_session_abort() {
        let mut e = ToastEngine::new();
        e.register_elicitation(
            ElicitationRequest {
                request_id: "el-1".into(),
                session_id: "s1".into(),
                toast_id: "tel-1".into(),
                is_url: false,
                title: "Credentials".into(),
                message: "Enter token".into(),
                url: None,
                fields: vec![
                    ElicitField {
                        name: "token".into(),
                        label: "Token".into(),
                        required: true,
                        kind: ElicitFieldKind::Text {
                            max_len: Some(8),
                            pattern: Some("^[a-zA-Z0-9_-]+$".into()),
                        },
                    },
                    ElicitField {
                        name: "env".into(),
                        label: "Env".into(),
                        required: true,
                        kind: ElicitFieldKind::Enum {
                            options: vec!["dev".into(), "prod".into()],
                            multi: false,
                        },
                    },
                ],
                created_at_ms: 10,
            },
            10,
        );
        assert_eq!(e.pending_elicitations_count(), 1);

        let bad_missing = ElicitationReplyRequest {
            action: ElicitationReplyAction::Accept,
            values: BTreeMap::new(),
        };
        assert!(e.validate_elicitation_reply("el-1", &bad_missing).is_err());

        let mut ok_vals = BTreeMap::new();
        ok_vals.insert("token".into(), Value::String("abc_123".into()));
        ok_vals.insert("env".into(), Value::String("prod".into()));
        let good = ElicitationReplyRequest {
            action: ElicitationReplyAction::Accept,
            values: ok_vals,
        };
        assert!(e.validate_elicitation_reply("el-1", &good).is_ok());
        assert_eq!(
            e.resolve_elicitation("el-1", &good, 20).0,
            CasOutcome::Applied
        );
        assert_eq!(
            e.resolve_elicitation("el-1", &good, 25).0,
            CasOutcome::Conflict
        );
        assert_eq!(
            e.resolve_elicitation("missing", &good, 30).0,
            CasOutcome::Gone
        );

        e.register_elicitation(
            ElicitationRequest {
                request_id: "el-2".into(),
                session_id: "s-abort".into(),
                toast_id: "tel-2".into(),
                is_url: true,
                title: "Auth".into(),
                message: "Open URL".into(),
                url: Some("https://example.com".into()),
                fields: vec![],
                created_at_ms: 40,
            },
            40,
        );
        assert_eq!(e.abort_session_elicitations("s-abort", 50).len(), 1);
        assert_eq!(e.pending_elicitations_count(), 0);
    }

    #[test]
    fn prunes_resolved_cas_entries_and_bounds_dedupe_keys_to_512() {
        let mut e = ToastEngine::new();
        for i in 0..600u64 {
            let rid = format!("d-{i}");
            let tid = format!("t-{i}");
            e.register_dialog(
                DialogRequest {
                    request_id: rid.clone(),
                    session_id: "s1".into(),
                    toast_id: tid,
                    title: "T".into(),
                    prompt: "P".into(),
                    options: vec!["Allow".into()],
                    created_at_ms: i,
                },
                i,
            );
            assert_eq!(e.resolve_dialog(&rid, "Allow", i).0, CasOutcome::Applied);
        }
        assert!(e.dialogs.len() <= MAX_RESOLVED_CAS_ENTRIES);
        assert!(e.resolved_dedupe_keys.len() <= MAX_RESOLVED_DEDUPE_KEYS);
        assert!(e.resolved_dedupe_order.len() <= MAX_RESOLVED_DEDUPE_KEYS);
    }
}

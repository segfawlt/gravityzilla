use crate::types::{
    CasOutcome, DialogRequest, ToastAction, ToastEvent, ToastRecord, ToastSeverity,
};
use std::collections::{HashMap, HashSet};

pub const MAX_INBOX_ITEMS: usize = 200;
pub const MAX_VISIBLE_TOASTS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastSideEffect {
    UndoArchive { session_id: String },
    DialogReply { request_id: String, choice: String },
}

#[derive(Debug, Clone)]
struct DialogEntry {
    request: DialogRequest,
    resolved: bool,
    choice: Option<String>,
}

#[derive(Debug, Clone)]
struct UndoEntry {
    toast_id: String,
    session_id: String,
    expires_at_ms: u64,
    used: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ToastEngine {
    pub active: Vec<ToastRecord>,
    pub inbox: Vec<ToastRecord>,
    dialogs: HashMap<String, DialogEntry>,
    undos: HashMap<String, UndoEntry>,
    resolved_dedupe_keys: HashSet<String>,
}

impl ToastEngine {
    pub fn new() -> Self {
        Self::default()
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
                self.resolved_dedupe_keys.insert(dk.clone());
            }
            self.push_inbox(r);
        }
        if let Some(r) = self.inbox.iter_mut().find(|r| r.id == toast_id) {
            r.resolved = true;
            r.updated_at_ms = now_ms;
            if let Some(ref dk) = r.dedupe_key {
                self.resolved_dedupe_keys.insert(dk.clone());
            }
        }
    }

    pub fn restore_persisted_inbox(&mut self, mut records: Vec<ToastRecord>) {
        records.truncate(MAX_INBOX_ITEMS);
        self.active.clear();
        self.resolved_dedupe_keys.clear();
        for rec in &mut records {
            let ephemeral = rec
                .actions
                .iter()
                .any(|a| a.dialog_request_id.is_some() || a.undo_token.is_some());
            if ephemeral {
                rec.resolved = true;
            }
            if rec.resolved {
                if let Some(ref dk) = rec.dedupe_key {
                    self.resolved_dedupe_keys.insert(dk.clone());
                }
            } else {
                self.active.push(rec.clone());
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
        out
    }

    pub fn upsert(&mut self, mut record: ToastRecord) -> ToastEvent {
        if let Some(ref dk) = record.dedupe_key
            && self.resolved_dedupe_keys.contains(dk)
        {
            record.resolved = true;
            return ToastEvent::Upsert { record };
        }
        let pos = record
            .dedupe_key
            .as_deref()
            .and_then(|dk| self.active.iter().position(|r| r.dedupe_key.as_deref() == Some(dk)))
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
        self.resolved_dedupe_keys.remove(&dedupe);
        self.dialogs.insert(
            dialog.request_id.clone(),
            DialogEntry {
                request: dialog.clone(),
                resolved: false,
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

    pub fn register_undo_archive(
        &mut self,
        session_id: &str,
        session_title: &str,
        undo_token: &str,
        ttl_ms: u64,
        now_ms: u64,
    ) -> ToastEvent {
        let (toast_id, exp) = (format!("undo:{undo_token}"), now_ms.saturating_add(ttl_ms));
        let dedupe = format!("undo:{undo_token}");
        self.resolved_dedupe_keys.remove(&dedupe);
        self.undos.insert(
            undo_token.into(),
            UndoEntry {
                toast_id: toast_id.clone(),
                session_id: session_id.into(),
                expires_at_ms: exp,
                used: false,
            },
        );
        self.upsert(ToastRecord {
            id: toast_id,
            dedupe_key: Some(dedupe),
            session_id: Some(session_id.into()),
            severity: ToastSeverity::Info,
            title: "Session archived".into(),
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
        let (tid, sid) = (e.toast_id.clone(), e.session_id.clone());
        self.mark_resolved(&tid, now_ms);
        (
            CasOutcome::Applied,
            Some(ToastEvent::Resolve {
                toast_id: tid,
                by_action: Some(action_id.into()),
            }),
            Some(ToastSideEffect::UndoArchive { session_id: sid }),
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
        let act = self
            .active
            .iter()
            .chain(self.inbox.iter())
            .find(|r| r.id == toast_id)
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
        match self
            .active
            .iter()
            .chain(self.inbox.iter())
            .find(|r| r.id == toast_id)
            .map(|r| r.resolved)
        {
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

    pub fn pending_undos_count(&self, now_ms: u64) -> usize {
        self.undos
            .values()
            .filter(|u| !u.used && now_ms <= u.expires_at_ms)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        if let ToastEvent::Upsert { record } = e.upsert(ToastRecord {
            id: "t1-dup".into(),
            dedupe_key: Some("dialog:r1".into()),
            session_id: Some("s1".into()),
            severity: ToastSeverity::ActionRequired,
            title: "Perm".into(),
            body: "Run?".into(),
            progress_pct: None,
            repeat_count: 1,
            actions: vec![],
            created_at_ms: 35,
            updated_at_ms: 35,
            expires_at_ms: None,
            resolved: false,
        }) {
            assert!(record.resolved);
        }
        assert!(e.active_stack(40).is_empty());

        e.register_undo_archive("s1", "T", "u1", 1000, 100);
        assert_eq!(
            e.resolve_toast_action("undo:u1", "undo", Some("u1"), 500).0,
            CasOutcome::Applied
        );
        assert_eq!(
            e.resolve_toast_action("undo:u1", "undo", Some("u1"), 600).0,
            CasOutcome::Conflict
        );
        e.register_undo_archive("s2", "T2", "u2", 100, 100);
        let (exp_out, exp_ev, _) = e.resolve_toast_action("undo:u2", "undo", Some("u2"), 500);
        assert_eq!(exp_out, CasOutcome::Gone);
        assert!(matches!(exp_ev, Some(ToastEvent::Resolve { .. })));
    }

    #[test]
    fn restore_persisted_inbox_preserves_order_and_abort_cleans_session_dialogs() {
        let mut e = ToastEngine::new();
        let r_newest = ToastRecord {
            id: "t-new".into(),
            dedupe_key: Some("dk-new".into()),
            session_id: Some("s1".into()),
            severity: ToastSeverity::Info,
            title: "Newest".into(),
            body: "B1".into(),
            progress_pct: None,
            repeat_count: 1,
            actions: vec![],
            created_at_ms: 20,
            updated_at_ms: 20,
            expires_at_ms: None,
            resolved: true,
        };
        let r_orphan_dlg = ToastRecord {
            id: "t-dlg".into(),
            dedupe_key: Some("dialog:old".into()),
            session_id: Some("s1".into()),
            severity: ToastSeverity::ActionRequired,
            title: "Old Perm".into(),
            body: "B2".into(),
            progress_pct: None,
            repeat_count: 1,
            actions: vec![ToastAction {
                id: "opt_0".into(),
                label: "Allow".into(),
                hotkey_hint: None,
                dialog_request_id: Some("old".into()),
                undo_token: None,
            }],
            created_at_ms: 10,
            updated_at_ms: 10,
            expires_at_ms: None,
            resolved: false,
        };
        e.restore_persisted_inbox(vec![r_newest, r_orphan_dlg]);
        assert_eq!(e.inbox()[0].id, "t-new");
        assert_eq!(e.inbox()[1].id, "t-dlg");
        assert!(
            e.inbox()[1].resolved,
            "orphan prior-epoch dialog must auto-resolve"
        );
        assert!(e.active_stack(30).is_empty());

        e.register_dialog(
            DialogRequest {
                request_id: "live-1".into(),
                session_id: "sess-a".into(),
                toast_id: "tst-live-1".into(),
                title: "Perm".into(),
                prompt: "Run?".into(),
                options: vec!["Allow".into(), "Deny".into()],
                created_at_ms: 50,
            },
            50,
        );
        assert_eq!(e.pending_dialogs_count(), 1);
        let aborted = e.abort_session_dialogs("sess-a", 60);
        assert_eq!(aborted.len(), 1);
        assert_eq!(e.pending_dialogs_count(), 0);
    }
}

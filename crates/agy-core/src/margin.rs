use crate::types::MarginSummary;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

fn is_valid_cid(cid: &str) -> bool {
    (8..=64).contains(&cid.len()) && cid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

pub fn find_brain_dir(home: &Path, cid: &str) -> Option<PathBuf> {
    if !is_valid_cid(cid) {
        return None;
    }
    for e in fs::read_dir(home.join(".gemini")).ok()?.flatten() {
        let p = e.path().join("brain").join(cid);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn first_str(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        v.get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

fn merge_counts(dst: &mut MarginSummary, v: &Value) {
    if let Some(m) = v.get("used_counts").and_then(Value::as_object) {
        for (k, val) in m {
            if let Some(n) = val.as_u64() {
                dst.used_counts.insert(k.clone(), n as u32);
            }
        }
    }
}

pub fn read_margin_summary(brain_dir: &Path) -> MarginSummary {
    let dir = brain_dir.join(".system_generated").join("margin");
    let mut s = MarginSummary::default();
    if let Some(i) = read_json(&dir.join("intent.json")) {
        s.ask = first_str(&i, &["ask", "intent", "prompt"]);
        s.take_label = first_str(&i, &["take", "take_label", "action"]);
        if let Some(ok) = i.get("take_ok").and_then(Value::as_bool) {
            s.take_ok = ok;
        }
        merge_counts(&mut s, &i);
    }
    if let Some(t) = read_json(&dir.join("topics.json")) {
        s.topic = first_str(&t, &["topic", "current", "title"]).or_else(|| {
            t.get("topics")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
        });
    }
    if let Some(o) = read_json(&dir.join("outcome.json")) {
        s.outcome_label = first_str(&o, &["outcome", "outcome_label", "label", "status"]);
        if let Some(ok) = o.get("diag_ok").and_then(Value::as_bool) {
            s.diag_ok = ok;
        }
        if let Some(ok) = o.get("watchdog_ok").and_then(Value::as_bool) {
            s.watchdog_ok = ok;
        }
        merge_counts(&mut s, &o);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_bad_cid_and_merges() {
        let base = std::env::temp_dir().join(format!("agy_m_{}", std::process::id()));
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
}

use std::cmp::Reverse;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agy_core::margin::is_valid_cid;
use agy_protocol::session::SessionId;
use agy_protocol::wire::TrashedSessionEntry;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::providers::acp::configure_child_safety;
use crate::providers::gemini_web::GwChatBinding;
use crate::store::meta_store::PersistedSessionMeta;
use crate::store::transcript_store::is_valid_session_filename;
use crate::store::{atomic_write_0600, ensure_dir_0700};

pub const TRASH_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const MANIFEST_FILENAME: &str = "manifest.json";
const SQLITE_PRUNE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TrashedAcpArtifact {
    product_dir: PathBuf,
    product_idx: usize,
    cid: String,
    rel_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TrashManifest {
    deleted_at_ms: u64,
    expires_at_ms: u64,
    persisted_meta: PersistedSessionMeta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gw_binding: Option<GwChatBinding>,
    #[serde(default)]
    trashed_acp_artifacts: Vec<TrashedAcpArtifact>,
}

impl TrashManifest {
    fn to_entry(&self) -> TrashedSessionEntry {
        let s = &self.persisted_meta.summary;
        TrashedSessionEntry {
            session_id: s.id.clone(),
            title: s.title.clone(),
            cwd: s.cwd.clone(),
            repo_group: s.repo_group.clone(),
            deleted_at_ms: self.deleted_at_ms,
            expires_at_ms: self.expires_at_ms,
            message_count: s.message_count,
        }
    }
}

pub fn resolve_agy_product_dirs(state_dir: &Path) -> Vec<PathBuf> {
    if let Some(raw) = std::env::var_os("AGY_CLI_DATA_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(raw);
        return if p.is_absolute() && p.is_dir() {
            vec![p]
        } else {
            Vec::new()
        };
    }
    if state_dir.starts_with(std::env::temp_dir()) {
        return Vec::new();
    }
    let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    else {
        return Vec::new();
    };
    [
        home.join(".gemini/antigravity-cli"),
        home.join(".gemini/antigravity"),
    ]
    .into_iter()
    .filter(|p| p.is_dir())
    .collect()
}

fn copy_nofollow_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing to copy symlink: {}", src.display()),
        ));
    }
    if meta.is_dir() {
        ensure_dir_0700(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let child_src = entry.path();
            let child_meta = fs::symlink_metadata(&child_src)?;
            if child_meta.file_type().is_symlink() {
                continue;
            }
            let child_dst = dst.join(entry.file_name());
            copy_nofollow_recursive(&child_src, &child_dst)?;
        }
        Ok(())
    } else if meta.is_file() {
        if let Some(parent) = dst.parent() {
            ensure_dir_0700(parent)?;
        }
        let mut reader = File::open(src)?;
        let mut writer = File::create(dst)?;
        io::copy(&mut reader, &mut writer)?;
        writer.sync_all()?;
        fs::set_permissions(dst, fs::Permissions::from_mode(0o600))?;
        Ok(())
    } else {
        Ok(())
    }
}

fn move_path_nofollow(src: &Path, dst: &Path) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() {
        return Ok(false);
    }
    if let Some(parent) = dst.parent() {
        ensure_dir_0700(parent)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => {
            if meta.is_file() {
                let _ = fs::set_permissions(dst, fs::Permissions::from_mode(0o600));
            } else if meta.is_dir() {
                let _ = fs::set_permissions(dst, fs::Permissions::from_mode(0o700));
            }
            Ok(true)
        }
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            copy_nofollow_recursive(src, dst)?;
            if meta.is_dir() {
                fs::remove_dir_all(src)?;
            } else {
                fs::remove_file(src)?;
            }
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

async fn prune_agy_summaries_db(product_dir: PathBuf, cid: String) {
    let sum_db = product_dir.join("conversation_summaries.db");
    let Ok(meta) = fs::symlink_metadata(&sum_db) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return;
    }
    let script = r#"
import contextlib, sqlite3, sys
db, cid = sys.argv[1], sys.argv[2]
with contextlib.closing(sqlite3.connect(db, timeout=3.0)) as conn:
    conn.execute("DELETE FROM conversation_summaries WHERE conversation_id = ?", (cid,))
    for tbl in ("conversations_fts", "conversation_parents"):
        with contextlib.suppress(sqlite3.OperationalError):
            conn.execute(f"DELETE FROM {tbl} WHERE conversation_id = ?", (cid,))
    conn.commit()
"#;
    let mut cmd = Command::new("python3");
    cmd.args(["-c", script])
        .arg(&sum_db)
        .arg(&cid)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_child_safety(&mut cmd);
    let _ = tokio::time::timeout(SQLITE_PRUNE_TIMEOUT, cmd.output()).await;
}

fn dir_mtime_ms(path: &Path) -> u64 {
    fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        })
}

pub struct TrashStore {
    trash_dir: PathBuf,
    transcripts_dir: PathBuf,
    agy_product_dirs: Vec<PathBuf>,
}

impl TrashStore {
    pub fn new(state_dir: PathBuf) -> Self {
        let agy_product_dirs = resolve_agy_product_dirs(&state_dir);
        Self {
            trash_dir: state_dir.join("trash"),
            transcripts_dir: state_dir.join("transcripts"),
            agy_product_dirs,
        }
    }

    #[cfg(test)]
    pub fn with_product_dirs(state_dir: PathBuf, agy_product_dirs: Vec<PathBuf>) -> Self {
        Self {
            trash_dir: state_dir.join("trash"),
            transcripts_dir: state_dir.join("transcripts"),
            agy_product_dirs,
        }
    }

    pub fn trash_dir(&self) -> &Path {
        &self.trash_dir
    }

    fn bundle_dir(&self, id: &SessionId) -> io::Result<PathBuf> {
        if !is_valid_session_filename(id.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid session id for trash path: {}", id.as_str()),
            ));
        }
        Ok(self.trash_dir.join(id.as_str()))
    }

    fn trash_session_sync(
        &self,
        persisted_meta: PersistedSessionMeta,
        gw_binding: Option<GwChatBinding>,
        trash_acp_cid: Option<&str>,
        now_ms: u64,
    ) -> io::Result<(TrashedSessionEntry, Vec<(PathBuf, String)>)> {
        let sid = persisted_meta.summary.id.clone();
        let bundle_dir = self.bundle_dir(&sid)?;
        ensure_dir_0700(&self.trash_dir)?;
        if bundle_dir.exists() || fs::symlink_metadata(&bundle_dir).is_ok() {
            let meta = fs::symlink_metadata(&bundle_dir)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                fs::remove_file(&bundle_dir)?;
            } else {
                fs::remove_dir_all(&bundle_dir)?;
            }
        }
        ensure_dir_0700(&bundle_dir)?;

        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let rollback = |moved: Vec<(PathBuf, PathBuf)>| {
            for (src, dst) in moved.into_iter().rev() {
                let _ = move_path_nofollow(&dst, &src);
            }
            let _ = fs::remove_dir_all(&bundle_dir);
        };

        let result: io::Result<(TrashManifest, Vec<(PathBuf, String)>)> = (|| {
            let jsonl_src = self.transcripts_dir.join(format!("{}.jsonl", sid.as_str()));
            let jsonl_dst = bundle_dir.join("transcript.jsonl");
            if move_path_nofollow(&jsonl_src, &jsonl_dst)? {
                moved.push((jsonl_src, jsonl_dst));
            }
            let turns_src = self
                .transcripts_dir
                .join(format!("{}.turns.json", sid.as_str()));
            let turns_dst = bundle_dir.join("turns.json");
            if move_path_nofollow(&turns_src, &turns_dst)? {
                moved.push((turns_src, turns_dst));
            }

            let mut trashed_acp_artifacts = Vec::new();
            let mut dbs_to_prune = Vec::new();
            if let Some(cid) = trash_acp_cid.filter(|c| is_valid_cid(c)) {
                let candidates = [
                    format!("conversations/{cid}.db"),
                    format!("conversations/{cid}.db-wal"),
                    format!("conversations/{cid}.db-shm"),
                    format!("conversations/{cid}.pb"),
                    format!("annotations/{cid}.pbtxt"),
                    format!("brain/{cid}"),
                ];
                for (idx, pdir) in self.agy_product_dirs.iter().enumerate() {
                    let mut rel_paths = Vec::new();
                    let acp_root = bundle_dir.join("acp").join(idx.to_string());
                    for rel in &candidates {
                        let src = pdir.join(rel);
                        let dst = acp_root.join(rel);
                        if move_path_nofollow(&src, &dst)? {
                            moved.push((src, dst));
                            rel_paths.push(rel.clone());
                        }
                    }
                    if !rel_paths.is_empty() {
                        trashed_acp_artifacts.push(TrashedAcpArtifact {
                            product_dir: pdir.clone(),
                            product_idx: idx,
                            cid: cid.to_string(),
                            rel_paths,
                        });
                    }
                    if pdir.join("conversation_summaries.db").is_file() {
                        dbs_to_prune.push((pdir.clone(), cid.to_string()));
                    }
                }
            }

            let manifest = TrashManifest {
                deleted_at_ms: now_ms,
                expires_at_ms: now_ms.saturating_add(TRASH_RETENTION_MS),
                persisted_meta,
                gw_binding,
                trashed_acp_artifacts,
            };
            let bytes = serde_json::to_vec(&manifest).map_err(io::Error::other)?;
            atomic_write_0600(&bundle_dir.join(MANIFEST_FILENAME), &bytes)?;
            Ok((manifest, dbs_to_prune))
        })();

        let (manifest, dbs_to_prune) = match result {
            Ok(ok) => ok,
            Err(err) => {
                rollback(moved);
                return Err(err);
            }
        };
        for artifact in &manifest.trashed_acp_artifacts {
            let lock_path = artifact
                .product_dir
                .join(format!("presence/{}.lock", artifact.cid));
            if fs::symlink_metadata(&lock_path)
                .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
            {
                let _ = fs::remove_file(&lock_path);
            }
        }
        let _ = self.reap_expired(now_ms);
        Ok((manifest.to_entry(), dbs_to_prune))
    }

    pub async fn trash_session(
        &self,
        persisted_meta: PersistedSessionMeta,
        gw_binding: Option<GwChatBinding>,
        trash_acp_cid: Option<&str>,
        now_ms: u64,
    ) -> io::Result<TrashedSessionEntry> {
        let store = TrashStore {
            trash_dir: self.trash_dir.clone(),
            transcripts_dir: self.transcripts_dir.clone(),
            agy_product_dirs: self.agy_product_dirs.clone(),
        };
        let cid_owned = trash_acp_cid.map(str::to_string);
        let (entry, dbs_to_prune) = tokio::task::spawn_blocking(move || {
            store.trash_session_sync(persisted_meta, gw_binding, cid_owned.as_deref(), now_ms)
        })
        .await
        .map_err(io::Error::other)??;
        for (pdir, cid) in dbs_to_prune {
            prune_agy_summaries_db(pdir, cid).await;
        }
        Ok(entry)
    }

    pub fn reap_expired(&self, now_ms: u64) -> usize {
        let Ok(entries) = fs::read_dir(&self.trash_dir) else {
            return 0;
        };
        let mut reaped = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                if fs::remove_file(&path).is_ok() {
                    reaped += 1;
                }
                continue;
            }
            if !meta.is_dir() {
                continue;
            }
            let manifest_path = path.join(MANIFEST_FILENAME);
            let expired = match fs::read(&manifest_path)
                .ok()
                .and_then(|b| serde_json::from_slice::<TrashManifest>(&b).ok())
            {
                Some(m) => m.expires_at_ms <= now_ms,
                None => now_ms.saturating_sub(dir_mtime_ms(&path)) >= TRASH_RETENTION_MS,
            };
            if expired && fs::remove_dir_all(&path).is_ok() {
                reaped += 1;
            }
        }
        reaped
    }

    pub fn list_trashed(&self, now_ms: u64) -> Vec<TrashedSessionEntry> {
        let _ = self.reap_expired(now_ms);
        let Ok(entries) = fs::read_dir(&self.trash_dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            let Ok(bytes) = fs::read(path.join(MANIFEST_FILENAME)) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_slice::<TrashManifest>(&bytes) else {
                continue;
            };
            out.push(manifest.to_entry());
        }
        out.sort_by_key(|e| (Reverse(e.deleted_at_ms), e.session_id.clone()));
        out
    }

    pub fn restore_session(
        &self,
        sid: &SessionId,
    ) -> io::Result<(PersistedSessionMeta, Option<GwChatBinding>)> {
        let bundle_dir = self.bundle_dir(sid)?;
        let meta = fs::symlink_metadata(&bundle_dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "trash bundle not found",
            ));
        }
        let manifest_path = bundle_dir.join(MANIFEST_FILENAME);
        let manifest_meta = fs::symlink_metadata(&manifest_path)?;
        if manifest_meta.file_type().is_symlink() || !manifest_meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid trash manifest file",
            ));
        }
        let raw = fs::read(&manifest_path)?;
        let manifest: TrashManifest = serde_json::from_slice(&raw).map_err(io::Error::other)?;
        if !is_valid_session_filename(manifest.persisted_meta.summary.id.as_str())
            || manifest.persisted_meta.summary.id != *sid
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid session id in trash manifest",
            ));
        }
        let target_sid = &manifest.persisted_meta.summary.id;
        ensure_dir_0700(&self.transcripts_dir)?;
        let jsonl_dst = self
            .transcripts_dir
            .join(format!("{}.jsonl", target_sid.as_str()));
        let turns_dst = self
            .transcripts_dir
            .join(format!("{}.turns.json", target_sid.as_str()));
        // Preflight destination paths before moving any file so restore never destroys the bundle.
        for dst in [&jsonl_dst, &turns_dst] {
            if fs::symlink_metadata(dst).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("restore destination already exists: {}", dst.display()),
                ));
            }
        }
        for artifact in &manifest.trashed_acp_artifacts {
            if !self.agy_product_dirs.contains(&artifact.product_dir) {
                continue;
            }
            let acp_root = bundle_dir.join("acp").join(artifact.product_idx.to_string());
            if fs::symlink_metadata(&acp_root).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "refusing to restore from symlinked acp dir",
                ));
            }
            for rel in &artifact.rel_paths {
                if Path::new(rel).is_absolute()
                    || rel.contains('\\')
                    || rel.contains('\0')
                    || rel.split('/').any(|seg| seg == "..")
                {
                    continue;
                }
                let dst = artifact.product_dir.join(rel);
                if fs::symlink_metadata(&dst).is_ok() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("restore destination already exists: {}", dst.display()),
                    ));
                }
            }
        }
        move_path_nofollow(&bundle_dir.join("transcript.jsonl"), &jsonl_dst)?;
        move_path_nofollow(&bundle_dir.join("turns.json"), &turns_dst)?;
        for artifact in &manifest.trashed_acp_artifacts {
            if !self.agy_product_dirs.contains(&artifact.product_dir) {
                continue;
            }
            let acp_root = bundle_dir.join("acp").join(artifact.product_idx.to_string());
            for rel in &artifact.rel_paths {
                if Path::new(rel).is_absolute()
                    || rel.contains('\\')
                    || rel.contains('\0')
                    || rel.split('/').any(|seg| seg == "..")
                {
                    continue;
                }
                let dst = artifact.product_dir.join(rel);
                move_path_nofollow(&acp_root.join(rel), &dst)?;
            }
        }
        fs::remove_dir_all(&bundle_dir)?;
        Ok((manifest.persisted_meta, manifest.gw_binding))
    }

    pub fn delete_permanently(&self, sid: &SessionId) -> io::Result<bool> {
        let bundle_dir = self.bundle_dir(sid)?;
        let meta = match fs::symlink_metadata(&bundle_dir) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        if meta.file_type().is_symlink() {
            fs::remove_file(&bundle_dir)?;
            return Ok(true);
        }
        if meta.is_dir() {
            fs::remove_dir_all(&bundle_dir)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn empty_trash(&self) -> io::Result<usize> {
        let entries = match fs::read_dir(&self.trash_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
        };
        let mut count = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                if fs::remove_file(&path).is_ok() {
                    count += 1;
                }
            } else if meta.is_dir() && fs::remove_dir_all(&path).is_ok() {
                count += 1;
            }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_protocol::session::SessionSummaryLite;
    use std::os::unix::fs::MetadataExt;
    use std::process::Command as StdCommand;

    fn unique_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agy_trash_{label}_{}_{}",
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_persisted(id: &str, title: &str, cid: Option<&str>) -> PersistedSessionMeta {
        PersistedSessionMeta {
            summary: SessionSummaryLite {
                id: SessionId::from(id),
                title: title.into(),
                cwd: "/tmp/proj".into(),
                repo_group: "proj".into(),
                message_count: 2,
                touched: true,
                acp_session_id: cid.map(str::to_string),
                ..Default::default()
            },
            btw_tabs: Vec::new(),
            active_btw_tab: None,
            quota_wait: None,
            external_run_anchor: None,
            active_worker_pid: None,
        }
    }

    #[tokio::test]
    async fn trash_bundles_transcript_and_acp_prunes_sqlite_and_restores() {
        let state_dir = unique_dir("bundle_state");
        let pdir = unique_dir("bundle_acp");
        let transcripts = state_dir.join("transcripts");
        fs::create_dir_all(&transcripts).unwrap();
        fs::write(transcripts.join("sess-1.jsonl"), b"{\"id\":\"m1\"}\n").unwrap();
        fs::write(transcripts.join("sess-1.turns.json"), b"{}").unwrap();

        let cid = "11111111-2222-3333-4444-555555555555";
        fs::create_dir_all(pdir.join("conversations")).unwrap();
        fs::create_dir_all(pdir.join("brain").join(cid)).unwrap();
        fs::create_dir_all(pdir.join("annotations")).unwrap();
        fs::create_dir_all(pdir.join("presence")).unwrap();
        fs::write(pdir.join(format!("conversations/{cid}.db")), b"dbbytes").unwrap();
        fs::write(pdir.join(format!("brain/{cid}/note.md")), b"notes").unwrap();
        fs::write(pdir.join(format!("annotations/{cid}.pbtxt")), b"ann").unwrap();
        fs::write(pdir.join(format!("presence/{cid}.lock")), b"").unwrap();

        let sum_db = pdir.join("conversation_summaries.db");
        let init_py = r#"
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
conn.execute("CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY)")
conn.execute("CREATE TABLE conversations_fts (conversation_id TEXT)")
conn.execute("CREATE TABLE conversation_parents (conversation_id TEXT)")
conn.execute("INSERT INTO conversation_summaries VALUES (?)", (sys.argv[2],))
conn.execute("INSERT INTO conversations_fts VALUES (?)", (sys.argv[2],))
conn.execute("INSERT INTO conversation_parents VALUES (?)", (sys.argv[2],))
conn.commit()
conn.close()
"#;
        assert!(
            StdCommand::new("python3")
                .args(["-c", init_py])
                .arg(&sum_db)
                .arg(cid)
                .status()
                .unwrap()
                .success()
        );

        let store = TrashStore::with_product_dirs(state_dir.clone(), vec![pdir.clone()]);
        let entry = store
            .trash_session(make_persisted("sess-1", "Alpha", Some(cid)), None, Some(cid), 1_000)
            .await
            .unwrap();
        assert_eq!(entry.session_id.as_str(), "sess-1");
        assert_eq!(entry.expires_at_ms, 1_000 + TRASH_RETENTION_MS);
        assert_eq!(fs::metadata(store.trash_dir()).unwrap().mode() & 0o777, 0o700);
        assert!(!transcripts.join("sess-1.jsonl").exists());
        assert!(!transcripts.join("sess-1.turns.json").exists());
        assert!(!pdir.join(format!("conversations/{cid}.db")).exists());
        assert!(!pdir.join(format!("brain/{cid}")).exists());
        assert!(!pdir.join(format!("presence/{cid}.lock")).exists());

        let count_out = StdCommand::new("python3")
            .args([
                "-c",
                "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); print(sum(c.execute(f'SELECT count(*) FROM {t} WHERE conversation_id=?',(sys.argv[2],)).fetchone()[0] for t in ('conversation_summaries','conversations_fts','conversation_parents')))",
            ])
            .arg(&sum_db)
            .arg(cid)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&count_out.stdout).trim(), "0");

        let listed = store.list_trashed(2_000);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title, "Alpha");

        let (restored, _) = store.restore_session(&SessionId::from("sess-1")).unwrap();
        assert_eq!(restored.summary.id.as_str(), "sess-1");
        assert!(transcripts.join("sess-1.jsonl").exists());
        assert!(transcripts.join("sess-1.turns.json").exists());
        assert!(pdir.join(format!("conversations/{cid}.db")).exists());
        assert!(pdir.join(format!("brain/{cid}/note.md")).exists());
        assert!(pdir.join(format!("annotations/{cid}.pbtxt")).exists());
        assert!(store.list_trashed(2_000).is_empty());

        let _ = fs::remove_dir_all(&state_dir);
        let _ = fs::remove_dir_all(&pdir);
    }

    #[tokio::test]
    async fn reap_expired_and_empty_trash_remove_bundles() {
        let state_dir = unique_dir("expiry");
        let store = TrashStore::with_product_dirs(state_dir.clone(), Vec::new());
        store
            .trash_session(make_persisted("sess-old", "Old", None), None, None, 100)
            .await
            .unwrap();
        store
            .trash_session(
                make_persisted("sess-new", "New", None),
                None,
                None,
                TRASH_RETENTION_MS,
            )
            .await
            .unwrap();

        let reaped = store.reap_expired(100 + TRASH_RETENTION_MS);
        assert_eq!(reaped, 1);
        let left = store.list_trashed(100 + TRASH_RETENTION_MS);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].session_id.as_str(), "sess-new");

        let emptied = store.empty_trash().unwrap();
        assert_eq!(emptied, 1);
        assert!(store.list_trashed(100 + TRASH_RETENTION_MS).is_empty());

        let _ = fs::remove_dir_all(&state_dir);
    }

    #[tokio::test]
    async fn restore_rejects_mismatched_manifest_id_and_preserves_bundle() {
        let state_dir = unique_dir("mismatch");
        let store = TrashStore::with_product_dirs(state_dir.clone(), Vec::new());
        store
            .trash_session(make_persisted("sess-a", "A", None), None, None, 100)
            .await
            .unwrap();
        let bundle = store.trash_dir().join("sess-a");
        let mut manifest: TrashManifest =
            serde_json::from_slice(&fs::read(bundle.join(MANIFEST_FILENAME)).unwrap()).unwrap();
        manifest.persisted_meta.summary.id = SessionId::from("sess-b");
        fs::write(
            bundle.join(MANIFEST_FILENAME),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        let err = store.restore_session(&SessionId::from("sess-a")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(bundle.exists(), "failed restore must preserve trash bundle");

        let _ = fs::remove_dir_all(&state_dir);
    }

    #[tokio::test]
    async fn restore_fails_with_already_exists_and_preserves_bundle() {
        let state_dir = unique_dir("exists");
        let transcripts = state_dir.join("transcripts");
        fs::create_dir_all(&transcripts).unwrap();
        let src_jsonl = transcripts.join("sess-c.jsonl");
        fs::write(&src_jsonl, b"{\"id\":\"orig\"}\n").unwrap();

        let store = TrashStore::with_product_dirs(state_dir.clone(), Vec::new());
        store
            .trash_session(make_persisted("sess-c", "C", None), None, None, 100)
            .await
            .unwrap();
        fs::write(&src_jsonl, b"{\"id\":\"stale\"}\n").unwrap();

        let err = store.restore_session(&SessionId::from("sess-c")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        let bundle = store.trash_dir().join("sess-c");
        assert!(bundle.exists(), "failed restore must preserve trash bundle");
        assert_eq!(fs::read(bundle.join("transcript.jsonl")).unwrap(), b"{\"id\":\"orig\"}\n");
        assert_eq!(fs::read(&src_jsonl).unwrap(), b"{\"id\":\"stale\"}\n");

        let _ = fs::remove_dir_all(&state_dir);
    }
}

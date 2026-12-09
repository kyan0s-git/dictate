use crate::blobs;
use dictate_core::transcript::{SpeakerRoles, TranscriptDoc};
use dictate_core::{
    DictateError, Result, SessionId, SessionSource, SessionState, TranscriptKind, Transition,
};
use dictate_crypto::{AuditChain, AuditRecord, Key, WrappedKey};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::path::Path;
use uuid::Uuid;

const SCHEMA_V1: &str = include_str!("schema.sql");
const SCHEMA_VERSION: i64 = 1;

fn db_err(e: rusqlite::Error) -> DictateError {
    DictateError::Storage(format!("db: {e}"))
}

pub fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub policy: Policy,
}

/// Per-workspace policy (SPEC §7.5, §9.7). Admin policy files can force values.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Policy {
    /// Delete audio after N days, keep text.
    pub audio_retention_days: Option<u32>,
    /// Delete the whole session after N days.
    pub session_retention_days: Option<u32>,
    pub allow_cloud_llm: bool,
    pub allow_voiceprints: bool,
    pub redaction: Redaction,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Redaction {
    #[default]
    Off,
    ExportsAndCloud,
    Everywhere,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionRow {
    pub id: SessionId,
    pub workspace_id: String,
    pub folder_id: Option<String>,
    pub title: String,
    pub state: SessionState,
    pub source: SessionSource,
    pub language: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub duration_ms: i64,
    pub created_at: i64,
    pub tags: Vec<String>,
    /// Why a `waiting` session waits ("power" or "later").
    #[serde(default)]
    pub wait: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchHit {
    pub session_id: SessionId,
    pub session_title: String,
    pub seg_id: u32,
    pub start_ms: u64,
    pub snippet: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

impl JobStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JobRow {
    pub session_id: SessionId,
    pub stage: String,
    pub status: JobStatus,
    pub attempt: u32,
    pub checkpoint: Option<Vec<u8>>,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NoteItemRow {
    pub kind: String,
    pub text: String,
    pub citations: Vec<u32>,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredNote {
    pub id: i64,
    pub template: String,
    pub model_id: String,
    pub created_at: i64,
    pub body: serde_json::Value,
}

pub struct Store {
    conn: Connection,
    master: Key,
}

impl Store {
    /// Open (or create) the database. `master` comes from the OS keystore.
    pub fn open(path: &Path, master: Key) -> Result<Self> {
        let conn = Connection::open(path).map_err(db_err)?;
        Self::init(conn, master)
    }

    /// In-memory database for tests.
    pub fn open_in_memory(master: Key) -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        Self::init(conn, master)
    }

    fn init(conn: Connection, master: Key) -> Result<Self> {
        let db_key = master.derive("db");
        conn.execute_batch(&format!(
            "PRAGMA key = \"x'{}'\";",
            db_key.to_sqlcipher_hex()
        ))
        .map_err(db_err)?;
        // Fails here if the key is wrong.
        conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
            r.get::<_, i64>(0)
        })
        .map_err(|_| DictateError::Crypto("database key rejected".into()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(db_err)?;
        let mut s = Self { conn, master };
        s.migrate()?;
        Ok(s)
    }

    fn migrate(&mut self) -> Result<()> {
        let v: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(db_err)?;
        if v > SCHEMA_VERSION {
            return Err(DictateError::Storage(format!(
                "database schema v{v} is newer than this app (v{SCHEMA_VERSION}); update Dictate"
            )));
        }
        if v < 1 {
            let tx = self.conn.transaction().map_err(db_err)?;
            tx.execute_batch(SCHEMA_V1).map_err(db_err)?;
            tx.execute_batch("PRAGMA user_version = 1")
                .map_err(db_err)?;
            tx.commit().map_err(db_err)?;
        }
        // Future migrations: expand → migrate → contract, one version at a time,
        // so the previous app version can still read the DB after a rollback.
        Ok(())
    }

    pub fn integrity_check(&self) -> Result<bool> {
        let r: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(db_err)?;
        Ok(r == "ok")
    }

    pub fn checkpoint(&self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .map_err(db_err)
    }

    /// Consistent encrypted snapshot (same key) for backups.
    pub fn backup_to(&self, path: &Path) -> Result<()> {
        let p = path.to_string_lossy().replace('\'', "''");
        self.conn
            .execute_batch(&format!("VACUUM INTO '{p}'"))
            .map_err(db_err)
    }

    // ---- workspaces ------------------------------------------------------

    pub fn create_workspace(
        &self,
        name: &str,
        kind: &str,
        policy: &Policy,
    ) -> Result<WorkspaceRow> {
        let id = Uuid::now_v7().to_string();
        let pj =
            serde_json::to_string(policy).map_err(|e| DictateError::Internal(e.to_string()))?;
        self.conn
            .execute(
                "INSERT INTO workspace(id,name,kind,policy_json,created_at) VALUES (?1,?2,?3,?4,?5)",
                params![id, name, kind, pj, now_ms()],
            )
            .map_err(db_err)?;
        self.audit("user", "workspace.create", &id)?;
        Ok(WorkspaceRow {
            id,
            name: name.into(),
            kind: kind.into(),
            policy: policy.clone(),
        })
    }

    pub fn workspaces(&self) -> Result<Vec<WorkspaceRow>> {
        let mut st = self
            .conn
            .prepare("SELECT id,name,kind,policy_json FROM workspace ORDER BY created_at")
            .map_err(db_err)?;
        let rows = st
            .query_map([], |r| {
                let pj: String = r.get(3)?;
                Ok(WorkspaceRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    kind: r.get(2)?,
                    policy: serde_json::from_str(&pj).unwrap_or_default(),
                })
            })
            .map_err(db_err)?;
        rows.collect::<std::result::Result<_, _>>().map_err(db_err)
    }

    pub fn ensure_default_workspace(&self) -> Result<WorkspaceRow> {
        if let Some(w) = self.workspaces()?.into_iter().next() {
            return Ok(w);
        }
        self.create_workspace("Personal", "personal", &Policy::default())
    }

    pub fn workspace_policy(&self, workspace_id: &str) -> Result<Policy> {
        let pj: String = self
            .conn
            .query_row(
                "SELECT policy_json FROM workspace WHERE id=?1",
                [workspace_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        Ok(serde_json::from_str(&pj).unwrap_or_default())
    }

    pub fn set_workspace_policy(&self, workspace_id: &str, policy: &Policy) -> Result<()> {
        let pj =
            serde_json::to_string(policy).map_err(|e| DictateError::Internal(e.to_string()))?;
        self.conn
            .execute(
                "UPDATE workspace SET policy_json=?1 WHERE id=?2",
                params![pj, workspace_id],
            )
            .map_err(db_err)?;
        self.audit("user", "workspace.policy", workspace_id)
    }

    /// Rename a workspace or change its kind.
    pub fn update_workspace(&self, id: &str, name: &str, kind: &str) -> Result<()> {
        let n = self
            .conn
            .execute(
                "UPDATE workspace SET name=?2, kind=?3 WHERE id=?1",
                params![id, name.trim(), kind],
            )
            .map_err(db_err)?;
        if n == 0 {
            return Err(DictateError::NotFound("workspace".into()));
        }
        self.audit("user", "workspace.update", id)
    }

    /// Delete an empty workspace (its sessions are deleted or moved first,
    /// so their keys are shredded and audio removed). The last workspace
    /// cannot be deleted.
    pub fn delete_workspace(&self, id: &str) -> Result<()> {
        let sessions: i64 = self
            .conn
            .query_row(
                "SELECT count(*) FROM session WHERE workspace_id=?1",
                [id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if sessions > 0 {
            return Err(DictateError::Policy(
                "the workspace still has sessions".into(),
            ));
        }
        if self.workspaces()?.len() <= 1 {
            return Err(DictateError::Policy(
                "the last workspace cannot be deleted".into(),
            ));
        }
        self.conn
            .execute("DELETE FROM workspace WHERE id=?1", [id])
            .map_err(db_err)?;
        self.conn
            .execute("DELETE FROM setting WHERE key=?1", [format!("vocab:{id}")])
            .map_err(db_err)?;
        self.audit("user", "workspace.delete", id)
    }

    /// Move a session to another workspace. Its retention follows the new
    /// workspace's policy, counted from when the session was created.
    pub fn move_session(&self, id: SessionId, workspace_id: &str) -> Result<()> {
        let policy = self.workspace_policy(workspace_id)?;
        let days = policy.session_retention_days.map(i64::from);
        let n = self
            .conn
            .execute(
                "UPDATE session SET workspace_id=?2,
                 retention_until = CASE WHEN ?3 IS NULL THEN NULL ELSE created_at + ?3 * 86400000 END,
                 updated_at=?4 WHERE id=?1",
                params![id.to_string(), workspace_id, days, now_ms()],
            )
            .map_err(db_err)?;
        if n == 0 {
            return Err(DictateError::NotFound("session".into()));
        }
        self.audit("user", "session.move", &format!("{id} {workspace_id}"))
    }

    /// Sessions in a workspace (ids only).
    pub fn workspace_session_ids(&self, workspace_id: &str) -> Result<Vec<SessionId>> {
        let mut st = self
            .conn
            .prepare("SELECT id FROM session WHERE workspace_id=?1")
            .map_err(db_err)?;
        let ids = st
            .query_map([workspace_id], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        ids.filter_map(|r| r.ok())
            .map(|s| {
                s.parse()
                    .map_err(|_| DictateError::Internal(format!("bad session id {s}")))
            })
            .collect()
    }

    // ---- sessions --------------------------------------------------------

    pub fn create_session(
        &self,
        workspace_id: &str,
        title: &str,
        source: SessionSource,
    ) -> Result<SessionRow> {
        let id = SessionId::new();
        let data_key = Key::generate();
        let wrapped = self.master.wrap(&data_key)?.to_bytes();
        let now = now_ms();
        let src = source_str(source);
        let policy = self.workspace_policy(workspace_id)?;
        let retention = policy
            .session_retention_days
            .map(|d| now + i64::from(d) * 86_400_000);
        self.conn
            .execute(
                "INSERT INTO session(id,workspace_id,title,state,source,data_key_wrapped,retention_until,created_at,updated_at)
                 VALUES (?1,?2,?3,'idle',?4,?5,?6,?7,?7)",
                params![id.to_string(), workspace_id, title, src, wrapped, retention, now],
            )
            .map_err(db_err)?;
        self.session(id)
    }

    /// Unwrap the session's data key. Fails after crypto-shredding.
    pub fn session_key(&self, id: SessionId) -> Result<Key> {
        let wrapped: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT data_key_wrapped FROM session WHERE id=?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| DictateError::NotFound("session".into()))?;
        let wrapped =
            wrapped.ok_or_else(|| DictateError::Crypto("session key was destroyed".into()))?;
        self.master.unwrap_key(&WrappedKey::from_bytes(&wrapped)?)
    }

    pub fn session(&self, id: SessionId) -> Result<SessionRow> {
        let mut rows = self.query_sessions("WHERE s.id = ?1", &[&id.to_string()])?;
        rows.pop()
            .ok_or_else(|| DictateError::NotFound("session".into()))
    }

    pub fn list_sessions(&self, workspace_id: Option<&str>) -> Result<Vec<SessionRow>> {
        match workspace_id {
            Some(w) => self.query_sessions(
                "WHERE s.workspace_id = ?1 ORDER BY s.created_at DESC",
                &[&w],
            ),
            None => self.query_sessions("ORDER BY s.created_at DESC", &[]),
        }
    }

    pub fn sessions_needing_recovery(&self) -> Result<Vec<SessionRow>> {
        self.query_sessions("WHERE s.state IN ('recording','paused','finalizing','recovering','waiting') ORDER BY s.created_at", &[])
    }

    fn query_sessions(&self, tail: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<SessionRow>> {
        let sql = format!(
            "SELECT s.id,s.workspace_id,s.folder_id,s.title,s.state,s.source,s.language,s.started_at,s.ended_at,
                    s.duration_ms,s.created_at,
                    (SELECT group_concat(t.name, char(31)) FROM session_tag st JOIN tag t ON t.id=st.tag_id WHERE st.session_id=s.id),
                    (SELECT value FROM setting WHERE key='wait:'||s.id)
             FROM session s {tail}"
        );
        let mut st = self.conn.prepare(&sql).map_err(db_err)?;
        let rows = st
            .query_map(args, |r| {
                let id: String = r.get(0)?;
                let state: String = r.get(4)?;
                let source: String = r.get(5)?;
                let tags: Option<String> = r.get(11)?;
                Ok((
                    id,
                    state,
                    source,
                    tags,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get::<_, Option<String>>(12)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (
                id,
                state,
                source,
                tags,
                workspace_id,
                folder_id,
                title,
                language,
                started_at,
                ended_at,
                duration_ms,
                created_at,
                wait,
            ) = row.map_err(db_err)?;
            out.push(SessionRow {
                id: id.parse()?,
                workspace_id,
                folder_id,
                title,
                state: SessionState::parse(&state)?,
                source: parse_source(&source),
                language,
                started_at,
                ended_at,
                duration_ms,
                created_at,
                tags: tags
                    .map(|t| t.split('\u{1f}').map(String::from).collect())
                    .unwrap_or_default(),
                wait: wait.filter(|_| state == "waiting"),
            });
        }
        Ok(out)
    }

    /// Apply a state transition: journal first, then update, atomically.
    pub fn transition(
        &mut self,
        id: SessionId,
        event: Transition,
        payload: serde_json::Value,
    ) -> Result<SessionState> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let cur: String = tx
            .query_row(
                "SELECT state FROM session WHERE id=?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| DictateError::NotFound("session".into()))?;
        let next = SessionState::parse(&cur)?.apply(event)?;
        let seq: i64 = tx
            .query_row(
                "SELECT coalesce(max(seq),0)+1 FROM session_event WHERE session_id=?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        let now = now_ms();
        let ev =
            serde_json::to_string(&event).map_err(|e| DictateError::Internal(e.to_string()))?;
        tx.execute(
            "INSERT INTO session_event(session_id,seq,type,payload,at) VALUES (?1,?2,?3,?4,?5)",
            params![
                id.to_string(),
                seq,
                ev.trim_matches('"'),
                payload.to_string(),
                now
            ],
        )
        .map_err(db_err)?;
        let extra = match event {
            Transition::Start => ", started_at = coalesce(started_at, ?3)",
            Transition::Stop => ", ended_at = ?3",
            _ => "",
        };
        let sql = format!("UPDATE session SET state=?1, updated_at=?3{extra} WHERE id=?2");
        tx.execute(&sql, params![next.as_str(), id.to_string(), now])
            .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(next)
    }

    /// Bookmark a moment on the session timeline (journalled as an event;
    /// does not change state).
    pub fn add_marker(&self, id: SessionId, at_ms: u64, label: &str) -> Result<()> {
        let payload = serde_json::json!({ "at_ms": at_ms, "label": label }).to_string();
        self.conn
            .execute(
                "INSERT INTO session_event(session_id,seq,type,payload,at)
                 VALUES (?1,(SELECT coalesce(max(seq),0)+1 FROM session_event WHERE session_id=?1),'marker',?2,?3)",
                params![id.to_string(), payload, now_ms()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn markers(&self, id: SessionId) -> Result<Vec<(u64, String)>> {
        let mut st = self
            .conn
            .prepare("SELECT payload FROM session_event WHERE session_id=?1 AND type='marker' ORDER BY seq")
            .map_err(db_err)?;
        let rows = st
            .query_map([id.to_string()], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            let v: serde_json::Value =
                serde_json::from_str(&r.map_err(db_err)?).unwrap_or_default();
            let at = v
                .get("at_ms")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let label = v
                .get("label")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push((at, label));
        }
        Ok(out)
    }

    pub fn update_session_meta(
        &self,
        id: SessionId,
        title: Option<&str>,
        language: Option<&str>,
        duration_ms: Option<i64>,
    ) -> Result<()> {
        self.conn
            .execute(
                "UPDATE session SET title=coalesce(?2,title), language=coalesce(?3,language),
                 duration_ms=coalesce(?4,duration_ms), updated_at=?5 WHERE id=?1",
                params![id.to_string(), title, language, duration_ms, now_ms()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn set_tags(&mut self, id: SessionId, tags: &[String]) -> Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        tx.execute(
            "DELETE FROM session_tag WHERE session_id=?1",
            [id.to_string()],
        )
        .map_err(db_err)?;
        for t in tags {
            tx.execute("INSERT OR IGNORE INTO tag(name) VALUES (?1)", [t])
                .map_err(db_err)?;
            tx.execute(
                "INSERT OR IGNORE INTO session_tag(session_id,tag_id) SELECT ?1, id FROM tag WHERE name=?2",
                params![id.to_string(), t],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    /// Crypto-shred: destroy the data key, then delete rows. Audio files are
    /// deleted by the caller; they are unreadable from this point regardless.
    pub fn delete_session(&mut self, id: SessionId) -> Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        tx.execute(
            "UPDATE session SET data_key_wrapped=NULL WHERE id=?1",
            [id.to_string()],
        )
        .map_err(db_err)?;
        tx.execute("DELETE FROM session WHERE id=?1", [id.to_string()])
            .map_err(db_err)?;
        // Per-session settings (template choice, speaker roles, why it is
        // waiting, its energy report).
        for k in ["template", "roles", "wait", "energy", "synced", "speakers"] {
            tx.execute("DELETE FROM setting WHERE key=?1", [format!("{k}:{id}")])
                .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        self.audit("user", "session.delete", &id.to_string())
    }

    /// Sessions whose retention period has passed (SPEC §7.5).
    pub fn expired_sessions(&self, now: i64) -> Result<Vec<SessionId>> {
        let mut st = self
            .conn
            .prepare("SELECT id FROM session WHERE retention_until IS NOT NULL AND retention_until <= ?1 AND state IN ('ready','needs_attention','idle')")
            .map_err(db_err)?;
        let ids = st
            .query_map([now], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for i in ids {
            out.push(i.map_err(db_err)?.parse()?);
        }
        Ok(out)
    }

    // ---- speakers ---------------------------------------------------------

    pub fn rename_speaker(&self, id: SessionId, label: u32, name: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO speaker(session_id,label,display_name) VALUES (?1,?2,?3)
                 ON CONFLICT(session_id,label) DO UPDATE SET display_name=excluded.display_name",
                params![id.to_string(), label, name],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Display names: names the user gave, else "Teacher" / "Classmate N"
    /// for a lecture whose roles were worked out (see [`Store::speaker_roles`]).
    pub fn speaker_names(&self, id: SessionId) -> Result<Vec<(u32, String)>> {
        let mut names = self.speaker_display_names(id)?;
        if let Some(r) = self.speaker_roles(id)? {
            let mut labels = r.classmates.clone();
            labels.push(r.teacher);
            for l in labels {
                if !names.iter().any(|(x, _)| *x == l) {
                    if let Some(n) = r.default_name(l) {
                        names.push((l, n));
                    }
                }
            }
            names.sort_by_key(|(l, _)| *l);
        }
        Ok(names)
    }

    pub fn speaker_roles(&self, id: SessionId) -> Result<Option<SpeakerRoles>> {
        Ok(self
            .setting(&format!("roles:{id}"))?
            .and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// Save (or with `None`, clear) a session's speaker roles.
    pub fn set_speaker_roles(&self, id: SessionId, roles: Option<&SpeakerRoles>) -> Result<()> {
        let key = format!("roles:{id}");
        match roles {
            Some(r) => self.set_setting(
                &key,
                &serde_json::to_string(r).map_err(|e| DictateError::Internal(e.to_string()))?,
            ),
            None => {
                self.conn
                    .execute("DELETE FROM setting WHERE key=?1", [key])
                    .map_err(db_err)?;
                Ok(())
            }
        }
    }

    /// Names the user gave speakers.
    fn speaker_display_names(&self, id: SessionId) -> Result<Vec<(u32, String)>> {
        let mut st = self
            .conn
            .prepare("SELECT label, display_name FROM speaker WHERE session_id=?1 AND display_name IS NOT NULL ORDER BY label")
            .map_err(db_err)?;
        let rows = st
            .query_map([id.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(db_err)?;
        rows.collect::<std::result::Result<_, _>>().map_err(db_err)
    }

    // ---- transcripts ------------------------------------------------------

    /// Save a transcript version. Segment text is indexed for search; the full
    /// doc (with word timings) is stored as a sealed, compressed blob.
    pub fn save_transcript(
        &mut self,
        id: SessionId,
        kind: TranscriptKind,
        doc: &TranscriptDoc,
    ) -> Result<i64> {
        let key = self.session_key(id)?;
        let aad = format!("transcript:{id}");
        let blob = blobs::seal_postcard(&key, doc, aad.as_bytes())?;
        let models = serde_json::to_string(&doc.model_ids)
            .map_err(|e| DictateError::Internal(e.to_string()))?;
        let tx = self.conn.transaction().map_err(db_err)?;
        tx.execute(
            "INSERT INTO transcript_version(session_id,kind,model_ids,blob,created_at) VALUES (?1,?2,?3,?4,?5)",
            params![id.to_string(), kind.as_str(), models, blob, now_ms()],
        )
        .map_err(db_err)?;
        let vid = tx.last_insert_rowid();
        // Only the newest version is searchable.
        tx.execute("DELETE FROM segment WHERE session_id=?1", [id.to_string()])
            .map_err(db_err)?;
        {
            let mut ins = tx
                .prepare("INSERT INTO segment(session_id,version_id,seg_id,speaker,start_ms,end_ms,text,avg_conf,overlap) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)")
                .map_err(db_err)?;
            for s in &doc.segments {
                ins.execute(params![
                    id.to_string(),
                    vid,
                    s.id,
                    s.speaker.map(|x| x.0),
                    s.start_ms as i64,
                    s.end_ms as i64,
                    s.text(),
                    f64::from(s.avg_confidence()),
                    s.has_overlap()
                ])
                .map_err(db_err)?;
            }
        }
        if let Some(lang) = &doc.language {
            tx.execute(
                "UPDATE session SET language=?2 WHERE id=?1",
                params![id.to_string(), lang],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(vid)
    }

    /// Latest transcript, preferring edited > final > live.
    pub fn latest_transcript(
        &self,
        id: SessionId,
    ) -> Result<Option<(TranscriptKind, TranscriptDoc)>> {
        let row: Option<(String, Vec<u8>)> = self
            .conn
            .query_row(
                "SELECT kind, blob FROM transcript_version WHERE session_id=?1
                 ORDER BY CASE kind WHEN 'edited' THEN 0 WHEN 'final' THEN 1 ELSE 2 END, id DESC LIMIT 1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)?;
        let Some((kind, blob)) = row else {
            return Ok(None);
        };
        let key = self.session_key(id)?;
        let doc = blobs::open_postcard(&key, &blob, format!("transcript:{id}").as_bytes())?;
        let kind = match kind.as_str() {
            "edited" => TranscriptKind::Edited,
            "final" => TranscriptKind::Final,
            _ => TranscriptKind::Live,
        };
        Ok(Some((kind, doc)))
    }

    /// Full-text search across all sessions (FTS5 trigram; ≥ 3 characters).
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let q = query.trim();
        if q.chars().count() < 3 {
            return Ok(Vec::new());
        }
        let fts_q = format!("\"{}\"", q.replace('"', "\"\""));
        let mut st = self
            .conn
            .prepare(
                "SELECT seg.session_id, s.title, seg.seg_id, seg.start_ms, snippet(segment_fts, 0, char(2), char(3), '…', 12)
                 FROM segment_fts JOIN segment seg ON seg.rowid = segment_fts.rowid
                 JOIN session s ON s.id = seg.session_id
                 WHERE segment_fts MATCH ?1 ORDER BY rank LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = st
            .query_map(params![fts_q, limit as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get(4)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (sid, title, seg_id, start, snippet) = row.map_err(db_err)?;
            out.push(SearchHit {
                session_id: sid.parse()?,
                session_title: title,
                seg_id,
                start_ms: start as u64,
                snippet,
            });
        }
        Ok(out)
    }

    // ---- notes ------------------------------------------------------------

    pub fn save_note(
        &mut self,
        id: SessionId,
        template: &str,
        model_id: &str,
        body: &serde_json::Value,
        items: &[NoteItemRow],
    ) -> Result<i64> {
        let key = self.session_key(id)?;
        let raw = serde_json::to_vec(body).map_err(|e| DictateError::Internal(e.to_string()))?;
        let blob = blobs::seal_bytes(&key, &raw, format!("note:{id}").as_bytes())?;
        let tx = self.conn.transaction().map_err(db_err)?;
        tx.execute(
            "INSERT INTO note(session_id,template,model_id,blob,created_at) VALUES (?1,?2,?3,?4,?5)",
            params![id.to_string(), template, model_id, blob, now_ms()],
        )
        .map_err(db_err)?;
        let nid = tx.last_insert_rowid();
        for it in items {
            let c = serde_json::to_string(&it.citations)
                .map_err(|e| DictateError::Internal(e.to_string()))?;
            tx.execute(
                "INSERT INTO note_item(note_id,kind,text,citations_json,verified) VALUES (?1,?2,?3,?4,?5)",
                params![nid, it.kind, it.text, c, it.verified],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(nid)
    }

    pub fn latest_note(&self, id: SessionId) -> Result<Option<StoredNote>> {
        let row: Option<(i64, String, String, i64, Vec<u8>)> = self
            .conn
            .query_row(
                "SELECT id,template,model_id,created_at,blob FROM note WHERE session_id=?1 ORDER BY id DESC LIMIT 1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(db_err)?;
        let Some((nid, template, model_id, created_at, blob)) = row else {
            return Ok(None);
        };
        let key = self.session_key(id)?;
        let raw = blobs::open_bytes(&key, &blob, format!("note:{id}").as_bytes())?;
        let body =
            serde_json::from_slice(&raw).map_err(|e| DictateError::Storage(e.to_string()))?;
        Ok(Some(StoredNote {
            id: nid,
            template,
            model_id,
            created_at,
            body,
        }))
    }

    // ---- jobs (resumable pipeline, SPEC §8.1) ------------------------------

    pub fn upsert_job(
        &self,
        id: SessionId,
        stage: &str,
        status: JobStatus,
        checkpoint: Option<&[u8]>,
        error_code: Option<&str>,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO job(session_id,stage,status,attempt,checkpoint_blob,error_code,updated_at)
                 VALUES (?1,?2,?3,CASE WHEN ?3='running' THEN 1 ELSE 0 END,?4,?5,?6)
                 ON CONFLICT(session_id,stage) DO UPDATE SET
                   status=excluded.status,
                   attempt=job.attempt + CASE WHEN excluded.status='running' THEN 1 ELSE 0 END,
                   checkpoint_blob=coalesce(excluded.checkpoint_blob, job.checkpoint_blob),
                   error_code=excluded.error_code,
                   updated_at=excluded.updated_at",
                params![id.to_string(), stage, status.as_str(), checkpoint, error_code, now_ms()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn jobs(&self, id: SessionId) -> Result<Vec<JobRow>> {
        let mut st = self
            .conn
            .prepare("SELECT stage,status,attempt,checkpoint_blob,error_code FROM job WHERE session_id=?1 ORDER BY id")
            .map_err(db_err)?;
        let rows = st
            .query_map([id.to_string()], |r| {
                let status: String = r.get(1)?;
                Ok(JobRow {
                    session_id: id,
                    stage: r.get(0)?,
                    status: JobStatus::parse(&status),
                    attempt: r.get(2)?,
                    checkpoint: r.get(3)?,
                    error_code: r.get(4)?,
                })
            })
            .map_err(db_err)?;
        rows.collect::<std::result::Result<_, _>>().map_err(db_err)
    }

    // ---- audit ----------------------------------------------------------------

    pub fn audit(&self, actor: &str, action: &str, object: &str) -> Result<()> {
        let prev: String = self
            .conn
            .query_row(
                "SELECT hash FROM audit_log ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?
            .unwrap_or_else(|| AuditChain::GENESIS.to_string());
        let rec = AuditChain::next(&prev, &now_rfc3339(), actor, action, object);
        self.conn
            .execute(
                "INSERT INTO audit_log(at,actor,action,object,prev_hash,hash) VALUES (?1,?2,?3,?4,?5,?6)",
                params![rec.at, rec.actor, rec.action, rec.object, rec.prev_hash, rec.hash],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn audit_log(&self) -> Result<Vec<AuditRecord>> {
        let mut st = self
            .conn
            .prepare("SELECT at,actor,action,object,prev_hash,hash FROM audit_log ORDER BY id")
            .map_err(db_err)?;
        let rows = st
            .query_map([], |r| {
                Ok(AuditRecord {
                    at: r.get(0)?,
                    actor: r.get(1)?,
                    action: r.get(2)?,
                    object: r.get(3)?,
                    prev_hash: r.get(4)?,
                    hash: r.get(5)?,
                })
            })
            .map_err(db_err)?;
        rows.collect::<std::result::Result<_, _>>().map_err(db_err)
    }

    // ---- settings --------------------------------------------------------------

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM setting WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db_err)
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM setting WHERE key=?1", [key])
            .map_err(db_err)?;
        Ok(())
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn
            .execute("INSERT INTO setting(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value])
            .map_err(db_err)?;
        Ok(())
    }
}

fn source_str(s: SessionSource) -> &'static str {
    match s {
        SessionSource::Mic => "mic",
        SessionSource::System => "system",
        SessionSource::Both => "both",
        SessionSource::Import => "import",
    }
}

fn parse_source(s: &str) -> SessionSource {
    match s {
        "system" => SessionSource::System,
        "both" => SessionSource::Both,
        "import" => SessionSource::Import,
        _ => SessionSource::Mic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_core::transcript::{Segment, Word};
    use dictate_core::SpeakerId;

    fn doc() -> TranscriptDoc {
        TranscriptDoc {
            language: Some("en".into()),
            model_ids: vec!["test".into()],
            segments: vec![
                Segment {
                    id: 0,
                    speaker: Some(SpeakerId(1)),
                    start_ms: 0,
                    end_ms: 1000,
                    words: vec![
                        Word::new("photosynthesis", 0, 500, 0.9),
                        Word::new("happens", 500, 1000, 0.8),
                    ],
                },
                Segment {
                    id: 1,
                    speaker: Some(SpeakerId(2)),
                    start_ms: 1000,
                    end_ms: 2000,
                    words: vec![Word::new("deadline", 1000, 2000, 0.95)],
                },
            ],
            gaps: vec![],
        }
    }

    fn store() -> Result<(Store, SessionRow)> {
        let s = Store::open_in_memory(Key::generate())?;
        let ws = s.ensure_default_workspace()?;
        let sess = s.create_session(&ws.id, "Bio 101", SessionSource::Mic)?;
        Ok((s, sess))
    }

    #[test]
    fn lifecycle_is_journalled() -> Result<()> {
        let (mut s, sess) = store()?;
        assert_eq!(
            s.transition(sess.id, Transition::Start, serde_json::json!({}))?,
            SessionState::Recording
        );
        assert_eq!(s.sessions_needing_recovery()?.len(), 1);
        assert!(s
            .transition(sess.id, Transition::JobsSucceeded, serde_json::json!({}))
            .is_err());
        s.transition(sess.id, Transition::Stop, serde_json::json!({}))?;
        s.transition(sess.id, Transition::JobsSucceeded, serde_json::json!({}))?;
        let row = s.session(sess.id)?;
        assert_eq!(row.state, SessionState::Ready);
        assert!(row.started_at.is_some() && row.ended_at.is_some());
        assert!(s.sessions_needing_recovery()?.is_empty());
        Ok(())
    }

    #[test]
    fn transcript_roundtrip_and_search() -> Result<()> {
        let (mut s, sess) = store()?;
        s.save_transcript(sess.id, TranscriptKind::Live, &doc())?;
        s.save_transcript(sess.id, TranscriptKind::Final, &doc())?;
        let (kind, d) = s
            .latest_transcript(sess.id)?
            .ok_or_else(|| DictateError::NotFound("t".into()))?;
        assert_eq!(kind, TranscriptKind::Final);
        assert_eq!(d, doc());
        let hits = s.search("synthes", 10)?;
        assert_eq!(hits.len(), 1, "only latest version is indexed");
        assert_eq!(hits[0].seg_id, 0);
        assert!(hits[0].snippet.contains('\u{2}'));
        assert!(s.search("zz", 10)?.is_empty());
        Ok(())
    }

    #[test]
    fn delete_crypto_shreds() -> Result<()> {
        let (mut s, sess) = store()?;
        s.save_transcript(sess.id, TranscriptKind::Final, &doc())?;
        s.delete_session(sess.id)?;
        assert!(s.session(sess.id).is_err());
        assert!(s.search("deadline", 10)?.is_empty());
        assert_eq!(AuditChain::verify(&s.audit_log()?), None);
        Ok(())
    }

    #[test]
    fn workspaces_can_be_renamed_emptied_moved_between_and_deleted() -> Result<()> {
        let (s, sess) = store()?;
        let home = s.session(sess.id)?.workspace_id;
        let short = s.create_workspace(
            "Chem",
            "course",
            &Policy {
                session_retention_days: Some(7),
                ..Default::default()
            },
        )?;
        s.update_workspace(&short.id, "Chemistry 201", "course")?;
        assert!(s.workspaces()?.iter().any(|w| w.name == "Chemistry 201"));
        assert!(s.update_workspace("nope", "x", "course").is_err());

        // Moving picks up the new workspace's retention, and back clears it.
        s.move_session(sess.id, &short.id)?;
        let row = s.session(sess.id)?;
        assert_eq!(row.workspace_id, short.id);
        assert_eq!(s.workspace_session_ids(&short.id)?, vec![sess.id]);
        let week = now_ms() + 8 * 86_400_000;
        assert_eq!(s.expired_sessions(week)?, vec![sess.id]);
        assert!(s.delete_workspace(&short.id).is_err(), "not empty");
        s.move_session(sess.id, &home)?;
        assert!(s.workspace_session_ids(&short.id)?.is_empty());
        assert!(s.expired_sessions(week)?.is_empty());

        s.set_setting(&format!("vocab:{}", short.id), "IAEA")?;
        s.delete_workspace(&short.id)?;
        assert_eq!(s.setting(&format!("vocab:{}", short.id))?, None);
        assert!(
            s.delete_workspace(&home).is_err(),
            "the last workspace stays"
        );
        Ok(())
    }

    #[test]
    fn lecture_roles_name_speakers_until_renamed() -> Result<()> {
        let (mut s, sess) = store()?;
        assert!(s.speaker_names(sess.id)?.is_empty());
        let roles = SpeakerRoles {
            teacher: 1,
            classmates: vec![3, 0],
            user_set: false,
        };
        s.set_speaker_roles(sess.id, Some(&roles))?;
        assert_eq!(s.speaker_roles(sess.id)?, Some(roles));
        s.rename_speaker(sess.id, 3, "Priya")?;
        assert_eq!(
            s.speaker_names(sess.id)?,
            vec![
                (0, "Classmate 1".to_string()),
                (1, "Teacher".to_string()),
                (3, "Priya".to_string()),
            ]
        );
        s.set_setting(&format!("template:{}", sess.id), "lecture")?;
        s.delete_session(sess.id)?;
        assert_eq!(s.setting(&format!("roles:{}", sess.id))?, None);
        assert_eq!(s.setting(&format!("template:{}", sess.id))?, None);
        Ok(())
    }

    #[test]
    fn notes_jobs_tags_settings() -> Result<()> {
        let (mut s, sess) = store()?;
        let items = vec![NoteItemRow {
            kind: "action".into(),
            text: "Submit lab".into(),
            citations: vec![1],
            verified: true,
        }];
        s.save_note(
            sess.id,
            "lecture",
            "extractive",
            &serde_json::json!({"summary": "x"}),
            &items,
        )?;
        assert_eq!(
            s.latest_note(sess.id)?.map(|n| n.body["summary"].clone()),
            Some(serde_json::json!("x"))
        );
        s.upsert_job(sess.id, "asr", JobStatus::Running, None, None)?;
        s.upsert_job(sess.id, "asr", JobStatus::Running, Some(b"cp"), None)?;
        let j = &s.jobs(sess.id)?[0];
        assert_eq!((j.attempt, j.checkpoint.as_deref()), (2, Some(&b"cp"[..])));
        s.set_tags(sess.id, &["exam".into(), "bio".into()])?;
        let mut tags = s.session(sess.id)?.tags;
        tags.sort();
        assert_eq!(tags, vec!["bio", "exam"]);
        s.set_setting("tier", "A")?;
        assert_eq!(s.setting("tier")?.as_deref(), Some("A"));
        Ok(())
    }

    #[test]
    fn retention_and_wrong_key() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("d.db");
        let master = Key::generate();
        {
            let s = Store::open(&path, master.clone())?;
            let ws = s.create_workspace(
                "Clinic",
                "project",
                &Policy {
                    session_retention_days: Some(0),
                    ..Policy::default()
                },
            )?;
            let mut s = s;
            let sess = s.create_session(&ws.id, "Visit", SessionSource::Mic)?;
            s.transition(sess.id, Transition::Import, serde_json::json!({}))?;
            s.transition(sess.id, Transition::JobsSucceeded, serde_json::json!({}))?;
            assert_eq!(s.expired_sessions(now_ms() + 1)?, vec![sess.id]);
            assert!(s.integrity_check()?);
        }
        assert!(matches!(
            Store::open(&path, Key::generate()),
            Err(DictateError::Crypto(_))
        ));
        assert!(Store::open(&path, master).is_ok());
        Ok(())
    }
}

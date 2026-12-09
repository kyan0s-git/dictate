//! Keep a folder of Markdown notes in step with the library, for Obsidian,
//! Logseq, a notes repo or any editor: one file per recording, under a
//! folder per workspace, with YAML front matter. When the folder is a Git
//! repository, each change can be committed (and pushed).
//!
//! The folder is outside the encrypted library: what is written there is
//! readable by anything that can read the folder. Settings say so.

use crate::export::{self, ExportInput, Format};
use crate::service::Service;
use dictate_core::{DictateError, Result, SessionId, SessionState};
use dictate_store::Redaction;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const DIR_KEY: &str = "sync_dir";
pub const GIT_KEY: &str = "sync_git";
pub const PUSH_KEY: &str = "sync_push";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncConfig {
    pub dir: PathBuf,
    /// Commit after writing, when `dir` is inside a Git repository.
    pub git: bool,
    /// Push after committing.
    pub push: bool,
}

/// What a sync did.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SyncReport {
    pub written: usize,
    pub unchanged: usize,
    pub committed: bool,
    /// Why committing or pushing did not work (the files are still written).
    pub git_error: Option<String>,
}

/// A file name that is safe on macOS, Windows and Linux.
pub fn safe_name(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '^' | '[' | ']' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let t: String = joined.trim_matches('.').chars().take(100).collect();
    if t.is_empty() {
        "Untitled".into()
    } else {
        t
    }
}

fn yaml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn local(ms: i64) -> chrono::DateTime<chrono::Local> {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .with_timezone(&chrono::Local)
}

impl Service {
    pub fn sync_config(&self) -> Result<Option<SyncConfig>> {
        let st = self.store()?;
        let Some(dir) = st.setting(DIR_KEY)?.filter(|d| !d.trim().is_empty()) else {
            return Ok(None);
        };
        Ok(Some(SyncConfig {
            dir: PathBuf::from(dir),
            git: st.setting(GIT_KEY)?.as_deref() == Some("true"),
            push: st.setting(PUSH_KEY)?.as_deref() == Some("true"),
        }))
    }

    /// The Markdown note for a session, with front matter.
    pub fn sync_markdown(&self, id: SessionId) -> Result<Option<(String, String)>> {
        let det = self.detail(id)?;
        let Some(doc) = det.transcript.as_ref() else {
            return Ok(None);
        };
        let st = self.store()?;
        let ws = st
            .workspaces()?
            .into_iter()
            .find(|w| w.id == det.session.workspace_id)
            .ok_or_else(|| DictateError::NotFound("workspace".into()))?;
        let policy = st.workspace_policy(&ws.id)?;
        drop(st);
        let note: Option<dictate_llm::NoteDoc> = det
            .note
            .as_ref()
            .and_then(|n| serde_json::from_value(n.body.clone()).ok());
        let names: HashMap<u32, String> = det.speakers.iter().cloned().collect();
        let input = ExportInput {
            title: &det.session.title,
            doc,
            note: note.as_ref(),
            speaker_names: &names,
            channel_aware: det.session.source == dictate_core::SessionSource::Both,
            redact: policy.redaction != Redaction::Off,
        };
        let when = local(det.session.started_at.unwrap_or(det.session.created_at));
        let mut fm = String::from("---\n");
        fm.push_str(&format!("title: {}\n", yaml_str(&det.session.title)));
        fm.push_str(&format!("date: {}\n", when.format("%Y-%m-%dT%H:%M:%S%:z")));
        fm.push_str(&format!(
            "duration: {}\n",
            yaml_str(&clock(det.session.duration_ms))
        ));
        fm.push_str(&format!("workspace: {}\n", yaml_str(&ws.name)));
        if let Some(l) = &det.session.language {
            fm.push_str(&format!("language: {l}\n"));
        }
        let mut tags = vec!["dictate".to_string()];
        tags.extend(det.session.tags.iter().map(|t| t.replace(' ', "-")));
        fm.push_str(&format!(
            "tags: [{}]\n",
            tags.iter()
                .map(|t| yaml_str(t))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        fm.push_str(&format!("dictate_id: {id}\n---\n\n"));
        let body = export::export(Format::Markdown, &input);
        let name = format!(
            "{}/{} {}.md",
            safe_name(&ws.name),
            when.format("%Y-%m-%d"),
            safe_name(&det.session.title)
        );
        Ok(Some((name, fm + &body)))
    }

    /// Write one session's note. Returns the paths it changed (relative to
    /// the folder). A note written earlier under another name (renamed,
    /// moved) is moved.
    fn sync_one(&self, cfg: &SyncConfig, id: SessionId) -> Result<Option<Vec<String>>> {
        let Some((rel, text)) = self.sync_markdown(id)? else {
            return Ok(None);
        };
        let path = cfg.dir.join(&rel);
        let key = format!("synced:{id}");
        let before = self.store()?.setting(&key)?;
        let mut changed = Vec::new();
        if let Some(old) = before.filter(|o| *o != rel) {
            let p = cfg.dir.join(&old);
            // Only a file we wrote (it carries our id) is removed.
            if std::fs::read_to_string(&p).is_ok_and(|t| t.contains(&format!("dictate_id: {id}")))
                && std::fs::remove_file(&p).is_ok()
            {
                changed.push(old);
            }
        }
        if std::fs::read_to_string(&path).is_ok_and(|t| t == text) {
            self.store()?.set_setting(&key, &rel)?;
            return Ok(Some(changed));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("md.tmp");
        std::fs::write(&tmp, &text)?;
        std::fs::rename(&tmp, &path)?;
        self.store()?.set_setting(&key, &rel)?;
        changed.push(rel);
        Ok(Some(changed))
    }

    /// Bring the folder up to date for `ids` (or every finished session).
    pub fn sync(&self, ids: Option<&[SessionId]>) -> Result<SyncReport> {
        let Some(cfg) = self.sync_config()? else {
            return Ok(SyncReport::default());
        };
        if !cfg.dir.is_dir() {
            return Err(DictateError::NotFound(format!(
                "the sync folder {}",
                cfg.dir.display()
            )));
        }
        let ids: Vec<SessionId> = match ids {
            Some(i) => i.to_vec(),
            None => self
                .store()?
                .list_sessions(None)?
                .into_iter()
                .filter(|s| s.state == SessionState::Ready)
                .map(|s| s.id)
                .collect(),
        };
        let mut rep = SyncReport::default();
        let mut titles = Vec::new();
        let mut paths = Vec::new();
        for id in ids {
            match self.sync_one(&cfg, id) {
                Ok(Some(changed)) if !changed.is_empty() => {
                    rep.written += 1;
                    paths.extend(changed);
                    if let Ok(s) = self.store().and_then(|st| st.session(id)) {
                        titles.push(s.title);
                    }
                }
                Ok(Some(_)) => rep.unchanged += 1,
                Ok(None) => {}
                Err(e) => tracing::warn!(code = %e.code(), "could not sync a session"),
            }
        }
        if rep.written > 0 {
            self.store()?
                .audit("user", "sync.write", &rep.written.to_string())?;
            if cfg.git {
                let msg = match titles.as_slice() {
                    [t] => format!("Dictate: {t}"),
                    _ => format!("Dictate: {} recordings", rep.written),
                };
                match git_commit(&cfg.dir, &paths, &msg, cfg.push) {
                    Ok(c) => rep.committed = c,
                    Err(e) => rep.git_error = Some(e.to_string()),
                }
            }
        }
        Ok(rep)
    }
}

fn clock(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| DictateError::Internal(format!("git could not run: {e}")))
}

/// Commit the files Dictate wrote or removed (`paths`, relative to `dir`).
/// Nothing else is staged or committed, so the rest of a notes repository
/// is left as it was. Returns whether a commit was made.
pub fn git_commit(dir: &Path, paths: &[String], message: &str, push: bool) -> Result<bool> {
    if paths.is_empty() {
        return Ok(false);
    }
    let inside = git(dir, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.status.success() {
        return Err(DictateError::Policy(
            "the sync folder is not a Git repository".into(),
        ));
    }
    let mut args = vec!["add", "--all", "--"];
    args.extend(paths.iter().map(String::as_str));
    let add = git(dir, &args)?;
    if !add.status.success() {
        return Err(DictateError::Internal(
            String::from_utf8_lossy(&add.stderr).trim().to_string(),
        ));
    }
    let mut args = vec!["diff", "--cached", "--quiet", "--"];
    args.extend(paths.iter().map(String::as_str));
    if git(dir, &args)?.status.success() {
        return Ok(false);
    }
    let mut args = vec!["commit", "--quiet", "-m", message, "--"];
    args.extend(paths.iter().map(String::as_str));
    let commit = git(dir, &args)?;
    if !commit.status.success() {
        return Err(DictateError::Internal(
            String::from_utf8_lossy(&commit.stderr).trim().to_string(),
        ));
    }
    if push {
        let p = git(dir, &["push", "--quiet"])?;
        if !p.status.success() {
            return Err(DictateError::Internal(format!(
                "committed, but the push failed: {}",
                String::from_utf8_lossy(&p.stderr).trim()
            )));
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_core::transcript::{Segment, TranscriptDoc, Word};
    use dictate_core::{SessionSource, TranscriptKind, Transition};
    use dictate_crypto::Key;
    use dictate_worker::paths::AppPaths;

    #[test]
    fn names_are_safe_everywhere() {
        assert_eq!(
            safe_name("Bio 101: cells/organelles?"),
            "Bio 101 cells organelles"
        );
        assert_eq!(safe_name("..."), "Untitled");
        assert_eq!(safe_name("a\tb\nc"), "a b c");
    }

    fn ready_session(svc: &Service, title: &str) -> Result<SessionId> {
        let mut st = svc.store()?;
        let ws = st.ensure_default_workspace()?;
        let id = st.create_session(&ws.id, title, SessionSource::Import)?.id;
        let doc = TranscriptDoc {
            segments: vec![Segment {
                id: 0,
                speaker: None,
                start_ms: 0,
                end_ms: 500,
                words: vec![
                    Word::new("Hello", 0, 200, 0.9),
                    Word::new("there.", 200, 500, 0.9),
                ],
            }],
            ..Default::default()
        };
        st.save_transcript(id, TranscriptKind::Final, &doc)?;
        st.transition(id, Transition::Start, serde_json::json!({}))?;
        st.transition(id, Transition::Stop, serde_json::json!({}))?;
        st.transition(id, Transition::JobsSucceeded, serde_json::json!({}))?;
        Ok(id)
    }

    #[test]
    fn the_folder_gets_one_note_per_recording_and_follows_renames() -> Result<()> {
        let lib = tempfile::tempdir()?;
        let vault = tempfile::tempdir()?;
        let svc = Service::open(AppPaths::new(lib.path()), Key::generate())?;
        let id = ready_session(&svc, "Week 3: Cells")?;
        // Not configured: nothing happens.
        assert_eq!(svc.sync(None)?, SyncReport::default());
        svc.store()?
            .set_setting(DIR_KEY, &vault.path().to_string_lossy())?;
        assert_eq!(svc.sync(None)?.written, 1);
        let (rel, _) = svc
            .sync_markdown(id)?
            .ok_or(DictateError::NotFound("md".into()))?;
        assert!(
            rel.starts_with("Personal/") && rel.ends_with(" Week 3 Cells.md"),
            "{rel}"
        );
        let text = std::fs::read_to_string(vault.path().join(&rel))?;
        assert!(
            text.starts_with("---\ntitle: \"Week 3: Cells\"\n"),
            "{text}"
        );
        assert!(text.contains("tags: [\"dictate\"]") && text.contains("Hello there."));
        // Unchanged on a second run.
        let again = svc.sync(None)?;
        assert_eq!((again.written, again.unchanged), (0, 1));
        // Renaming moves the file.
        svc.store()?
            .update_session_meta(id, Some("Cells"), None, None)?;
        assert_eq!(svc.sync(Some(&[id]))?.written, 1);
        assert!(!vault.path().join(&rel).exists());
        let files: Vec<_> = std::fs::read_dir(vault.path().join("Personal"))?.collect();
        assert_eq!(files.len(), 1);
        Ok(())
    }

    #[test]
    fn changes_are_committed_when_the_folder_is_a_git_repository() -> Result<()> {
        let have_git = Command::new("git").arg("--version").output().is_ok();
        if !have_git {
            return Ok(());
        }
        let lib = tempfile::tempdir()?;
        let vault = tempfile::tempdir()?;
        let v = vault.path();
        for args in [
            &["init", "--quiet"][..],
            &["config", "user.email", "test@example.invalid"],
            &["config", "user.name", "Test"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(v, args)?;
        }
        std::fs::write(v.join("mine.md"), "not Dictate's")?;
        let svc = Service::open(AppPaths::new(lib.path()), Key::generate())?;
        ready_session(&svc, "Standup")?;
        {
            let st = svc.store()?;
            st.set_setting(DIR_KEY, &v.to_string_lossy())?;
            st.set_setting(GIT_KEY, "true")?;
        }
        let rep = svc.sync(None)?;
        assert!(rep.committed, "{rep:?}");
        let log = git(v, &["log", "--format=%s"])?;
        assert_eq!(
            String::from_utf8_lossy(&log.stdout).trim(),
            "Dictate: Standup"
        );
        let untracked = git(v, &["status", "--porcelain"])?;
        assert_eq!(
            String::from_utf8_lossy(&untracked.stdout).trim(),
            "?? mine.md"
        );
        // Nothing new: no empty commit.
        assert!(!svc.sync(None)?.committed);
        // A rename commits the move.
        let id = svc.store()?.list_sessions(None)?[0].id;
        svc.store()?
            .update_session_meta(id, Some("Daily standup"), None, None)?;
        assert!(svc.sync(None)?.committed);
        let tracked = git(v, &["ls-files"])?;
        let tracked = String::from_utf8_lossy(&tracked.stdout).to_string();
        assert!(
            tracked.contains("Daily standup.md") && !tracked.contains(" Standup.md"),
            "{tracked}"
        );
        Ok(())
    }
}

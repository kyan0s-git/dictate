//! The open library: store + paths + master key, with launch-time recovery
//! and retention (SPEC §4.4, §7.5).

use dictate_audio::spool;
use dictate_core::{
    DictateError, Result, SessionId, SessionState, TranscriptDoc, TranscriptKind, Transition,
};
use dictate_crypto::Key;
use dictate_store::{now_ms, JobRow, SessionRow, Store, StoredNote};
use dictate_worker::paths::{exists, AppPaths};
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, MutexGuard};

pub struct Service {
    pub paths: AppPaths,
    master: Key,
    store: Mutex<Store>,
}

/// How much a speaker counts in a recording's notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerPriority {
    /// The main speaker: the notes centre on them.
    Focus,
    Normal,
    /// Kept in the transcript, never in the notes.
    LeaveOut,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionDetail {
    pub session: SessionRow,
    pub transcript_kind: Option<TranscriptKind>,
    pub transcript: Option<TranscriptDoc>,
    pub note: Option<StoredNote>,
    pub speakers: Vec<(u32, String)>,
    pub jobs: Vec<JobRow>,
    pub markers: Vec<(u64, String)>,
    pub template: Option<String>,
    /// Speaker priorities: the main speaker the notes centre on, and
    /// speakers left out of the notes.
    pub roles: Option<dictate_core::SpeakerRoles>,
    /// Ids of the segments the notes leave out: side remarks while there is
    /// a main speaker, and everything said by left-out speakers.
    pub kept_out: Vec<u32>,
    /// Why a `waiting` session waits: "power" or "later".
    pub wait: Option<String>,
    /// Per-stage processing time and the engines used (the energy report).
    pub energy: Option<serde_json::Value>,
    /// A cleaned-up listening copy exists.
    pub clean_audio: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LaunchReport {
    /// Sessions that need (re-)finalisation, oldest first.
    pub to_finalize: Vec<SessionId>,
    pub recovered_recordings: usize,
    pub quarantined_chunks: usize,
    pub expired_deleted: usize,
    pub audio_purged: usize,
}

impl Service {
    pub fn open(paths: AppPaths, master: Key) -> Result<Self> {
        paths.ensure()?;
        let store = Store::open(&paths.db(), master.clone())?;
        if !store.integrity_check()? {
            return Err(DictateError::Storage(
                "library failed its integrity check; restore from a backup".into(),
            ));
        }
        store.ensure_default_workspace()?;
        Ok(Self {
            paths,
            master,
            store: Mutex::new(store),
        })
    }

    pub fn master(&self) -> &Key {
        &self.master
    }

    pub fn store(&self) -> Result<MutexGuard<'_, Store>> {
        self.store
            .lock()
            .map_err(|_| DictateError::Internal("store lock poisoned".into()))
    }

    /// Launch-time recovery (SPEC §4.4): any session left mid-recording is
    /// moved to Recovering, its spool is scanned (bad chunks quarantined), and
    /// it is queued for finalisation, as are sessions whose finalisation was
    /// interrupted. Then retention runs.
    pub fn on_launch(&self) -> Result<LaunchReport> {
        let mut rep = LaunchReport::default();
        {
            let mut store = self.store()?;
            for s in store.sessions_needing_recovery()? {
                if matches!(s.state, SessionState::Recording | SessionState::Paused) {
                    store.transition(
                        s.id,
                        Transition::CrashDetected,
                        serde_json::json!({ "at": now_ms() }),
                    )?;
                    store.audit("system", "session.recovered", &s.id.to_string())?;
                    rep.recovered_recordings += 1;
                }
                let sp = self.paths.spool(s.id);
                if exists(&sp) {
                    let key = store.session_key(s.id)?;
                    match spool::recover(&sp, &key) {
                        Ok(r) => rep.quarantined_chunks += r.quarantined.len(),
                        Err(e) => tracing::error!(code = %e.code(), "spool recovery failed"),
                    }
                }
                rep.to_finalize.push(s.id);
            }
        }
        // A process killed mid-write (force quit, power loss) leaves a
        // half-written temp file next to the audio; the real file was never
        // replaced, so the temp file is only clutter.
        if let Ok(dir) = std::fs::read_dir(self.paths.audio_dir()) {
            for e in dir.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "tmp") {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        rep.expired_deleted = self.retention_sweep()?;
        rep.audio_purged = self.audio_retention_sweep()?;
        Ok(rep)
    }

    /// Delete sessions past their retention date.
    pub fn retention_sweep(&self) -> Result<usize> {
        let ids = self.store()?.expired_sessions(now_ms())?;
        for id in &ids {
            self.delete_session(*id)?;
        }
        Ok(ids.len())
    }

    /// Delete audio (keep text) for sessions older than their workspace's
    /// audio retention.
    pub fn audio_retention_sweep(&self) -> Result<usize> {
        let store = self.store()?;
        let now = now_ms();
        let mut n = 0;
        for ws in store.workspaces()? {
            let Some(days) = ws.policy.audio_retention_days else {
                continue;
            };
            let cutoff = now - i64::from(days) * 86_400_000;
            for s in store.list_sessions(Some(&ws.id))? {
                if s.state != SessionState::Ready || s.ended_at.unwrap_or(s.created_at) > cutoff {
                    continue;
                }
                let files: Vec<_> = self
                    .paths
                    .session_files(s.id)
                    .into_iter()
                    .filter(|p| !p.to_string_lossy().ends_with(".spool"))
                    .collect();
                if files.is_empty() {
                    continue;
                }
                for f in files {
                    std::fs::remove_file(f)?;
                }
                store.audit("system", "session.audio_purged", &s.id.to_string())?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Crypto-shred a session: destroy its key, rows and audio files.
    pub fn delete_session(&self, id: SessionId) -> Result<()> {
        self.store()?.delete_session(id)?;
        for f in self.paths.session_files(id) {
            if let Err(e) = std::fs::remove_file(&f) {
                tracing::warn!(error = %e, "could not remove session file (already unreadable)");
            }
        }
        Ok(())
    }

    /// Delete a workspace. Its sessions move to `move_to`, or are deleted
    /// (keys shredded, audio removed) when it is `None`.
    pub fn delete_workspace(&self, id: &str, move_to: Option<&str>) -> Result<Vec<SessionId>> {
        if move_to == Some(id) {
            return Err(DictateError::Policy(
                "choose another workspace to move the recordings to".into(),
            ));
        }
        if self.store()?.workspaces()?.len() <= 1 {
            return Err(DictateError::Policy(
                "the last workspace cannot be deleted".into(),
            ));
        }
        let ids = self.store()?.workspace_session_ids(id)?;
        for s in &ids {
            match move_to {
                Some(to) => self.store()?.move_session(*s, to)?,
                None => self.delete_session(*s)?,
            }
        }
        self.store()?.delete_workspace(id)?;
        Ok(ids)
    }

    /// Correct a word or phrase everywhere in a session's transcript and
    /// notes (saved as an edited version). With `remember`, the correction
    /// joins the workspace vocabulary so later recordings get it right.
    pub fn replace_in_session(
        &self,
        id: SessionId,
        find: &str,
        replace: &str,
        remember: bool,
    ) -> Result<usize> {
        let mut st = self.store()?;
        let Some((_, mut doc)) = st.latest_transcript(id)? else {
            return Err(DictateError::NotFound("transcript".into()));
        };
        let mut n = doc.replace_phrase(find, replace);
        if n > 0 {
            st.save_transcript(id, TranscriptKind::Edited, &doc)?;
        }
        if let Some(note) = st.latest_note(id)? {
            if let Ok(mut nd) = serde_json::from_value::<dictate_llm::notes::NoteDoc>(note.body) {
                let fix = |t: &mut String| {
                    let (out, k) = dictate_core::transcript::replace_in_text(t, find, replace);
                    *t = out;
                    k
                };
                let mut k = fix(&mut nd.summary);
                if let Some(t) = nd.title.as_mut() {
                    k += fix(t);
                }
                for sec in &mut nd.sections {
                    for it in &mut sec.items {
                        k += fix(&mut it.text);
                    }
                }
                if k > 0 {
                    let items: Vec<dictate_store::NoteItemRow> = nd
                        .sections
                        .iter()
                        .flat_map(|s| {
                            s.items.iter().map(|i| dictate_store::NoteItemRow {
                                kind: s.key.clone(),
                                text: i.text.clone(),
                                citations: i.citations.clone(),
                                verified: i.verified,
                            })
                        })
                        .collect();
                    let body = serde_json::to_value(&nd)
                        .map_err(|e| DictateError::Internal(e.to_string()))?;
                    st.save_note(id, &note.template, &note.model_id, &body, &items)?;
                    n += k;
                }
            }
        }
        if remember && !replace.trim().is_empty() {
            let ws = st.session(id)?.workspace_id;
            let k = format!("vocab:{ws}");
            let cur = st.setting(&k)?.unwrap_or_default();
            if !cur.lines().any(|l| l.trim() == replace.trim()) {
                let sep = if cur.is_empty() || cur.ends_with('\n') {
                    ""
                } else {
                    "\n"
                };
                st.set_setting(&k, &format!("{cur}{sep}{}", replace.trim()))?;
            }
        }
        st.audit("user", "transcript.replace", &id.to_string())?;
        Ok(n)
    }

    pub fn detail(&self, id: SessionId) -> Result<SessionDetail> {
        let store = self.store()?;
        let session = store.session(id)?;
        let (transcript_kind, transcript) = match store.latest_transcript(id)? {
            Some((k, d)) => (Some(k), Some(d)),
            None => (None, None),
        };
        let roles = store.speaker_roles(id)?;
        let kept_out = match (&roles, &transcript) {
            (Some(r), Some(t)) => r.kept_out(&t.segments),
            _ => Vec::new(),
        };
        Ok(SessionDetail {
            session,
            transcript_kind,
            transcript,
            note: store.latest_note(id)?,
            speakers: store.speaker_names(id)?,
            jobs: store.jobs(id)?,
            markers: store.markers(id)?,
            template: store.setting(&format!("template:{id}"))?,
            roles,
            kept_out,
            wait: store.setting(&format!("wait:{id}"))?,
            energy: store
                .setting(&format!("energy:{id}"))?
                .and_then(|v| serde_json::from_str(&v).ok()),
            clean_audio: self.paths.clean_opus(id).exists(),
        })
    }

    /// The user sets how much `label` counts in the notes: the main speaker
    /// (at most one; the notes centre on them and leave out others' side
    /// remarks), normal, or left out entirely. Later processing keeps these
    /// choices. The caller regenerates the notes.
    pub fn set_speaker_priority(
        &self,
        id: SessionId,
        label: u32,
        priority: SpeakerPriority,
    ) -> Result<()> {
        let store = self.store()?;
        let known = store.latest_transcript(id)?.is_some_and(|(_, d)| {
            d.segments
                .iter()
                .any(|s| s.speaker.is_some_and(|x| x.0 == label))
        });
        let mut roles = store.speaker_roles(id)?.unwrap_or_default();
        if !known && roles.focus != Some(label) && !roles.others.contains(&label) {
            return Err(DictateError::NotFound(format!("speaker {label}")));
        }
        roles.left_out.retain(|&l| l != label);
        if roles.focus == Some(label) {
            roles.focus = None;
        }
        match priority {
            SpeakerPriority::Focus => {
                if let Some(old) = roles.focus.replace(label) {
                    roles.others.push(old);
                }
                roles.others.retain(|&l| l != label);
            }
            SpeakerPriority::Normal => {}
            SpeakerPriority::LeaveOut => roles.left_out.push(label),
        }
        roles.left_out.sort_unstable();
        roles.user_set = true;
        store.set_speaker_roles(id, Some(&roles))
    }

    /// Decrypted session audio for playback: 16 kHz mono i16 (channels mixed).
    /// `clean`: the cleaned-up listening copy where one was made, else the
    /// original.
    pub fn playback_pcm(&self, id: SessionId, clean: bool) -> Result<Vec<i16>> {
        use dictate_worker::pipeline::{load_audio, load_clean, mix_down};
        let key = self.store()?.session_key(id)?;
        let mono = match clean
            .then(|| load_clean(&self.paths, &key, id))
            .transpose()?
        {
            Some(Some(c)) => c,
            _ => mix_down(&load_audio(&self.paths, &key, id)?),
        };
        Ok(mono
            .iter()
            .map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
            .collect())
    }

    /// Whether a cleaned-up listening copy exists.
    pub fn has_clean_audio(&self, id: SessionId) -> bool {
        self.paths.clean_opus(id).exists()
    }

    /// Playback as an in-memory WAV (served to the webview from memory only;
    /// never written to disk in the clear).
    pub fn playback_wav(&self, id: SessionId, clean: bool) -> Result<Vec<u8>> {
        Ok(wav_bytes(&self.playback_pcm(id, clean)?, 16_000))
    }

    /// Encrypted backup of the database (SQLCipher online backup).
    pub fn backup(&self) -> Result<std::path::PathBuf> {
        let ts = now_ms();
        let path = self.paths.backups_dir().join(format!("dictate-{ts}.db"));
        self.store()?.backup_to(&path)?;
        self.store()?
            .audit("user", "library.backup", &path.to_string_lossy())?;
        Ok(path)
    }
}

impl crate::queue::QueueHost for Service {
    fn battery_setting(&self) -> crate::power::BatterySetting {
        let v = self
            .store()
            .ok()
            .and_then(|s| s.setting(crate::power::BatterySetting::KEY).ok().flatten());
        crate::power::BatterySetting::parse(v.as_deref())
    }

    fn wait_reason(&self, id: SessionId) -> Option<crate::queue::WaitReason> {
        let v = self.store().ok()?.setting(&format!("wait:{id}")).ok()??;
        crate::queue::WaitReason::parse(&v)
    }

    fn hold(&self, id: SessionId, reason: crate::queue::WaitReason) -> bool {
        let Ok(mut st) = self.store() else {
            return false;
        };
        let Ok(s) = st.session(id) else {
            return false;
        };
        let key = format!("wait:{id}");
        let same = st.setting(&key).ok().flatten().as_deref() == Some(reason.as_str());
        if s.state == SessionState::Waiting && same {
            return false;
        }
        if let Err(e) = st.set_setting(&key, reason.as_str()) {
            tracing::warn!(code = %e.code(), "could not record why a session waits");
            return false;
        }
        if s.state != SessionState::Waiting {
            if let Err(e) = st.transition(
                id,
                Transition::Defer,
                serde_json::json!({ "reason": reason.as_str() }),
            ) {
                tracing::warn!(code = %e.code(), "could not hold session");
                return false;
            }
        }
        true
    }

    fn release(&self, id: SessionId) {
        if let Ok(st) = self.store() {
            let _ = st.delete_setting(&format!("wait:{id}"));
        }
    }

    fn paused(&self) -> bool {
        self.store()
            .ok()
            .and_then(|s| s.setting(PROCESSING_PAUSED).ok().flatten())
            .as_deref()
            == Some("true")
    }

    fn set_paused(&self, paused: bool) {
        if let Ok(st) = self.store() {
            let r = if paused {
                st.set_setting(PROCESSING_PAUSED, "true")
            } else {
                st.delete_setting(PROCESSING_PAUSED)
            };
            if let Err(e) = r {
                tracing::warn!(code = %e.code(), "could not save whether processing is paused");
            }
        }
    }
}

/// Setting: processing is paused (Library and the recording page).
pub const PROCESSING_PAUSED: &str = "processing_paused";

pub fn wav_bytes(pcm: &[i16], rate: u32) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + pcm.len() * 2);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * 2).to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_audio::spool::{SpoolWriter, SyncPolicy};
    use dictate_core::SessionSource;
    use dictate_store::Policy;

    #[test]
    fn launch_recovers_interrupted_recording_and_applies_retention() -> Result<()> {
        let d = tempfile::tempdir()?;
        let paths = AppPaths::new(d.path());
        let master = Key::generate();
        let id;
        let old;
        {
            let svc = Service::open(paths.clone(), master.clone())?;
            let mut st = svc.store()?;
            let ws = st.ensure_default_workspace()?;
            let s = st.create_session(&ws.id, "Crashy", SessionSource::Mic)?;
            st.transition(s.id, Transition::Start, serde_json::json!({}))?;
            let key = st.session_key(s.id)?;
            let mut w = SpoolWriter::create(
                &paths.spool(s.id),
                &key,
                *s.id.0.as_bytes(),
                1,
                16_000,
                SyncPolicy::EveryChunk,
            )?;
            w.write(&vec![100i16; 48_000])?;
            drop(w);
            id = s.id;
            st.add_marker(id, 1500, "important")?;

            let ws2 = st.create_workspace(
                "Clinic",
                "project",
                &Policy {
                    session_retention_days: Some(0),
                    ..Default::default()
                },
            )?;
            let o = st.create_session(&ws2.id, "Expired", SessionSource::Import)?;
            old = o.id;
        }
        let svc = Service::open(paths.clone(), master)?;
        let rep = svc.on_launch()?;
        assert_eq!(rep.to_finalize, vec![id]);
        assert_eq!(rep.recovered_recordings, 1);
        assert_eq!(rep.expired_deleted, 1);
        assert!(svc.store()?.session(old).is_err());
        let det = svc.detail(id)?;
        assert_eq!(det.session.state, SessionState::Recovering);
        assert_eq!(det.markers, vec![(1500, "important".to_string())]);
        // No clean copy yet: the original is played.
        let wav = svc.playback_wav(id, true)?;
        assert_eq!(&wav[..4], b"RIFF");
        assert!(wav.len() > 90_000);
        svc.delete_session(id)?;
        assert!(paths.session_files(id).is_empty());
        Ok(())
    }

    #[test]
    fn deleting_a_workspace_moves_or_deletes_its_recordings() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = AppPaths::new(dir.path());
        let svc = Service::open(paths.clone(), Key::generate())?;
        let (a, b, keep, gone) = {
            let st = svc.store()?;
            let home = st.ensure_default_workspace()?;
            let a = st.create_workspace("A", "course", &Policy::default())?;
            let b = st.create_workspace("B", "project", &Policy::default())?;
            let keep = st.create_session(&a.id, "Keep", SessionSource::Import)?.id;
            let gone = st.create_session(&b.id, "Gone", SessionSource::Import)?.id;
            assert!(svc.delete_workspace(&a.id, Some(&a.id)).is_err());
            (a.id, b.id, keep, (gone, home.id))
        };
        std::fs::create_dir_all(paths.audio_dir())?;
        std::fs::write(paths.clean_opus(gone.0), b"x")?;
        assert_eq!(svc.delete_workspace(&a, Some(&gone.1))?, vec![keep]);
        assert_eq!(svc.store()?.session(keep)?.workspace_id, gone.1);
        assert_eq!(svc.delete_workspace(&b, None)?, vec![gone.0]);
        assert!(svc.store()?.session(gone.0).is_err());
        assert!(paths.session_files(gone.0).is_empty());
        assert!(
            svc.delete_workspace(&gone.1, None).is_err(),
            "last one stays"
        );
        Ok(())
    }

    #[test]
    fn a_correction_fixes_transcript_and_notes_and_is_remembered() -> Result<()> {
        use dictate_core::transcript::{Segment, TranscriptDoc, Word};
        let dir = tempfile::tempdir()?;
        let svc = Service::open(AppPaths::new(dir.path()), Key::generate())?;
        let (id, ws) = {
            let st = svc.store()?;
            let ws = st.ensure_default_workspace()?;
            (
                st.create_session(&ws.id, "Talk", SessionSource::Import)?.id,
                ws.id,
            )
        };
        let doc = TranscriptDoc {
            segments: vec![Segment {
                id: 0,
                speaker: None,
                start_ms: 0,
                end_ms: 300,
                words: vec![
                    Word::new("The", 0, 100, 0.9),
                    Word::new("IEA", 100, 200, 0.9),
                    Word::new("inspects.", 200, 300, 0.9),
                ],
            }],
            ..Default::default()
        };
        let note = dictate_llm::notes::NoteDoc {
            template: "meeting".into(),
            title: Some("IEA visit".into()),
            summary: "The IEA came.".into(),
            sections: vec![],
            generator: "extractive".into(),
            dropped_unsupported: 0,
            summary_dropped: 0,
        };
        {
            let mut st = svc.store()?;
            st.save_transcript(id, TranscriptKind::Final, &doc)?;
            st.save_note(
                id,
                "meeting",
                "extractive",
                &serde_json::to_value(&note).map_err(|e| DictateError::Internal(e.to_string()))?,
                &[],
            )?;
            st.set_setting(&format!("vocab:{ws}"), "Okafor")?;
        }
        assert_eq!(svc.replace_in_session(id, "iea", "IAEA", true)?, 3);
        let det = svc.detail(id)?;
        assert_eq!(det.transcript_kind, Some(TranscriptKind::Edited));
        let t = det.transcript.map(|d| d.segments[0].text());
        assert_eq!(t.as_deref(), Some("The IAEA inspects."));
        let body = svc.store()?.latest_note(id)?.map(|n| n.body);
        assert_eq!(
            body.as_ref().and_then(|b| b["summary"].as_str()),
            Some("The IAEA came.")
        );
        assert_eq!(
            svc.store()?.setting(&format!("vocab:{ws}"))?.as_deref(),
            Some("Okafor\nIAEA")
        );
        // Remembering twice does not add it twice.
        svc.replace_in_session(id, "nothing", "IAEA", true)?;
        assert_eq!(
            svc.store()?.setting(&format!("vocab:{ws}"))?.as_deref(),
            Some("Okafor\nIAEA")
        );
        Ok(())
    }

    #[test]
    fn the_user_sets_speaker_priorities_and_the_notes_follow() -> Result<()> {
        use dictate_core::transcript::{Segment, TranscriptDoc, Word};
        use dictate_core::{SpeakerId, SpeakerRoles, TranscriptKind};
        let d = tempfile::tempdir()?;
        let svc = Service::open(AppPaths::new(d.path()), Key::generate())?;
        let id = {
            let st = svc.store()?;
            let ws = st.ensure_default_workspace()?;
            st.create_session(&ws.id, "Seminar", SessionSource::Import)?
                .id
        };
        let seg = |id: u32, sp: u32, a: u64, z: u64, text: &str| Segment {
            id,
            speaker: Some(SpeakerId(sp)),
            start_ms: a,
            end_ms: z,
            words: vec![Word::new(text, a, z, 1.0)],
        };
        let doc = TranscriptDoc {
            language: None,
            model_ids: vec![],
            segments: vec![
                seg(0, 0, 0, 30_000, "Talk."),
                seg(1, 1, 10_000, 12_000, "psst"),
                seg(2, 2, 31_000, 33_000, "hm"),
            ],
            gaps: vec![],
        };
        svc.store()?
            .save_transcript(id, TranscriptKind::Final, &doc)?;
        // Guessed wrong: speaker 2 taken for the main speaker.
        svc.store()?.set_speaker_roles(
            id,
            Some(&SpeakerRoles {
                focus: Some(2),
                others: vec![0, 1],
                ..Default::default()
            }),
        )?;
        svc.set_speaker_priority(id, 0, SpeakerPriority::Focus)?;
        let det = svc.detail(id)?;
        let r = det.roles.unwrap_or_default();
        assert_eq!((r.focus, r.user_set), (Some(0), true));
        assert_eq!(det.speakers[0], (0, "Main speaker".to_string()));
        // "psst" over the main speaker is a side remark; "hm" in a pause is
        // not a question or an answer either.
        assert_eq!(det.kept_out, vec![1, 2]);
        // Nobody in focus: everything counts.
        svc.set_speaker_priority(id, 0, SpeakerPriority::Normal)?;
        let det = svc.detail(id)?;
        assert_eq!(det.roles.and_then(|r| r.focus), None);
        assert!(det.kept_out.is_empty() && det.speakers.is_empty());
        // A left-out speaker is dropped whatever they say.
        svc.set_speaker_priority(id, 0, SpeakerPriority::LeaveOut)?;
        assert_eq!(svc.detail(id)?.kept_out, vec![0]);
        assert!(svc
            .set_speaker_priority(id, 9, SpeakerPriority::Focus)
            .is_err());
        Ok(())
    }

    #[test]
    fn held_sessions_wait_survive_a_restart_and_are_cleaned_up() -> Result<()> {
        use crate::queue::{QueueHost, WaitReason};
        let d = tempfile::tempdir()?;
        let paths = AppPaths::new(d.path());
        let master = Key::generate();
        let svc = Service::open(paths.clone(), master.clone())?;
        let id = {
            let mut st = svc.store()?;
            let ws = st.ensure_default_workspace()?;
            let s = st.create_session(&ws.id, "Later", SessionSource::Import)?;
            st.transition(s.id, Transition::Import, serde_json::json!({}))?;
            s.id
        };
        assert!(svc.hold(id, WaitReason::Power));
        assert!(!svc.hold(id, WaitReason::Power));
        assert!(svc.hold(id, WaitReason::Later));
        assert_eq!(svc.detail(id)?.session.state, SessionState::Waiting);
        assert_eq!(svc.detail(id)?.wait.as_deref(), Some("later"));
        drop(svc);
        // After a restart it is queued again and still marked "later".
        let svc = Service::open(paths, master)?;
        assert_eq!(svc.on_launch()?.to_finalize, vec![id]);
        assert_eq!(svc.wait_reason(id), Some(WaitReason::Later));
        svc.release(id);
        assert_eq!(svc.wait_reason(id), None);
        svc.store()?.set_setting(&format!("energy:{id}"), "{}")?;
        svc.hold(id, WaitReason::Power);
        svc.delete_session(id)?;
        let st = svc.store()?;
        assert_eq!(st.setting(&format!("wait:{id}"))?, None);
        assert_eq!(st.setting(&format!("energy:{id}"))?, None);
        Ok(())
    }
}

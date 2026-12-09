use dictate_core::SessionId;
use std::path::{Path, PathBuf};

/// On-disk layout (SPEC §7.1).
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
}

impl AppPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [
            self.audio_dir(),
            self.models_dir(),
            self.logs_dir(),
            self.backups_dir(),
        ] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
    pub fn db(&self) -> PathBuf {
        self.root.join("dictate.db")
    }
    pub fn audio_dir(&self) -> PathBuf {
        self.root.join("audio")
    }
    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn backups_dir(&self) -> PathBuf {
        self.root.join("backups")
    }
    pub fn spool(&self, id: SessionId) -> PathBuf {
        self.audio_dir().join(format!("{id}.spool"))
    }
    pub fn opus(&self, id: SessionId, channel: usize) -> PathBuf {
        self.audio_dir().join(format!("{id}.ch{channel}.opus.enc"))
    }
    /// The cleaned-up listening copy (mono), see `dictate_audio::enhance`.
    pub fn clean_opus(&self, id: SessionId) -> PathBuf {
        self.audio_dir().join(format!("{id}.clean.opus.enc"))
    }
    /// Every audio file belonging to a session (for deletion).
    pub fn session_files(&self, id: SessionId) -> Vec<PathBuf> {
        let prefix = id.to_string();
        std::fs::read_dir(self.audio_dir())
            .map(|rd| {
                rd.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with(&prefix))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn model_dir(&self, id: &str) -> PathBuf {
        self.models_dir().join(id)
    }
}

pub fn exists(p: &Path) -> bool {
    p.try_exists().unwrap_or(false)
}

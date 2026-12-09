//! Model manifest (SPEC §11.2): a signed JSON list of models with per-file
//! SHA-256. Downloads happen in the app; this module verifies.

use base64::Engine as _;
use dictate_core::{DictateError, Result, Tier};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Vad,
    LiveAsr,
    FinalAsr,
    Segmentation,
    Embedding,
    Denoiser,
    /// Target-speaker extraction for overlapped speech.
    VoiceExtractor,
    Llm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFile {
    /// Path relative to the model's directory.
    pub path: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    /// Path of this file inside the entry's [`ModelEntry::archive`]: it is
    /// extracted from there instead of downloaded on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    pub version: String,
    pub role: Role,
    /// Backend-specific kind: moonshine, nemo_transducer, whisper, silero,
    /// pyannote, speaker_embedding, gtcrn, gguf …
    pub kind: String,
    pub license: String,
    /// Credit the licence requires (CC-BY: creator, title, source, licence
    /// and changes), shown in Settings → About.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// Speaker-embedding models: cosine-distance threshold for the
    /// second-stage clustering (`dictate_diar::recluster`), tuned per model.
    /// Without one, the first-pass clustering is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_threshold: Option<f32>,
    pub tiers: Vec<Tier>,
    /// Tiers on which this recogniser is also installed as the fallback for
    /// chunks the tier's own final ASR model returns almost nothing for
    /// (`dictate_asr::longform::transcribe_long_with`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_tiers: Vec<Tier>,
    pub languages: Vec<String>,
    /// Platforms this model runs on (`macos-aarch64`, `linux-x86_64`, …; see
    /// [`current_platform`]). Empty: every platform. A platform-specific
    /// model is installed in addition to the tier's default for its role
    /// (e.g. the Neural Engine Parakeet next to the ONNX one it falls back to).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
    pub files: Vec<ModelFile>,
    /// A `.tar.bz2` the files with a `member` come from (some publishers,
    /// e.g. sherpa-onnx releases, ship models only as archives). It is
    /// verified, unpacked and deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<ModelFile>,
}

/// `<os>-<arch>` of this build, as used in [`ModelEntry::platforms`].
pub fn current_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

impl ModelEntry {
    pub fn supports_platform(&self, platform: &str) -> bool {
        self.platforms.is_empty() || self.platforms.iter().any(|p| p == platform)
    }

    /// Bytes to download: the archive, plus files that are not in it.
    pub fn download_size(&self) -> u64 {
        self.archive.as_ref().map_or(0, |a| a.size)
            + self
                .files
                .iter()
                .filter(|f| f.member.is_none())
                .map(|f| f.size)
                .sum::<u64>()
    }

    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    pub min_app_version: String,
    pub models: Vec<ModelEntry>,
}

/// Wire format: `{"manifest": <Manifest>, "signature": <base64 Ed25519 over the
/// exact UTF-8 bytes of the "manifest" value as served>}`. The signed bytes
/// are kept verbatim (no re-serialisation).
#[derive(Debug, Deserialize)]
struct Signed<'a> {
    #[serde(borrow)]
    manifest: &'a serde_json::value::RawValue,
    signature: String,
}

pub fn verify_manifest(signed_json: &str, public_key_b64: &str) -> Result<Manifest> {
    let crypto = |m: &str| DictateError::Crypto(format!("manifest: {m}"));
    let signed: Signed<'_> =
        serde_json::from_str(signed_json).map_err(|e| crypto(&e.to_string()))?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let pk: [u8; 32] = b64
        .decode(public_key_b64)
        .map_err(|_| crypto("bad key"))?
        .try_into()
        .map_err(|_| crypto("bad key length"))?;
    let key = VerifyingKey::from_bytes(&pk).map_err(|_| crypto("bad key"))?;
    let sig: [u8; 64] = b64
        .decode(&signed.signature)
        .map_err(|_| crypto("bad signature"))?
        .try_into()
        .map_err(|_| crypto("bad signature length"))?;
    key.verify(
        signed.manifest.get().as_bytes(),
        &Signature::from_bytes(&sig),
    )
    .map_err(|_| crypto("signature does not verify"))?;
    serde_json::from_str(signed.manifest.get()).map_err(|e| crypto(&e.to_string()))
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Check every file of an installed model.
pub fn verify_installed(entry: &ModelEntry, dir: &Path) -> Result<()> {
    for f in &entry.files {
        let p = dir.join(&f.path);
        let got = sha256_file(&p)
            .map_err(|_| DictateError::Model(format!("{}: missing {}", entry.id, f.path)))?;
        if !got.eq_ignore_ascii_case(&f.sha256) {
            return Err(DictateError::Model(format!(
                "{}: {} failed hash check",
                entry.id, f.path
            )));
        }
    }
    Ok(())
}

/// Default model id per role for a hardware tier (SPEC §12.1), on this
/// platform.
pub fn defaults_for<'a>(manifest: &'a Manifest, tier: Tier, language: &str) -> Vec<&'a ModelEntry> {
    defaults_for_platform(manifest, tier, language, &current_platform())
}

pub fn defaults_for_platform<'a>(
    manifest: &'a Manifest,
    tier: Tier,
    language: &str,
    platform: &str,
) -> Vec<&'a ModelEntry> {
    use std::collections::HashMap;
    let lang_ok = |m: &ModelEntry| {
        m.languages.is_empty() || m.languages.iter().any(|l| l == language || l == "*")
    };
    let mut by_role: HashMap<Role, &ModelEntry> = HashMap::new();
    for m in &manifest.models {
        if !lang_ok(m) || !m.tiers.contains(&tier) || !m.platforms.is_empty() {
            continue;
        }
        by_role.entry(m.role).or_insert(m);
    }
    let mut v: Vec<_> = by_role.into_values().collect();
    for m in &manifest.models {
        let extra = m.fallback_tiers.contains(&tier)
            || (!m.platforms.is_empty() && m.tiers.contains(&tier));
        if lang_ok(m) && extra && m.supports_platform(platform) && !v.iter().any(|x| x.id == m.id) {
            v.push(m);
        }
    }
    v.sort_by_key(|m| format!("{:?}", m.role));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn signed_manifest_roundtrip_and_tamper() -> Result<()> {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let b64 = base64::engine::general_purpose::STANDARD;
        let body = r#"{"schema":1,"min_app_version":"0.1.0","models":[{"id":"silero","version":"5","role":"vad","kind":"silero","license":"MIT","tiers":["A","B","C"],"languages":[],"files":[]}]}"#;
        let sig = b64.encode(sk.sign(body.as_bytes()).to_bytes());
        let pk = b64.encode(sk.verifying_key().to_bytes());
        let signed = format!(r#"{{"manifest":{body},"signature":"{sig}"}}"#);
        let m = verify_manifest(&signed, &pk)?;
        assert_eq!(m.models[0].id, "silero");
        assert_eq!(defaults_for(&m, Tier::A, "en").len(), 1);
        let tampered = signed.replace("\"MIT\"", "\"GPL\"");
        assert!(verify_manifest(&tampered, &pk).is_err());
        Ok(())
    }

    #[test]
    fn file_hash() -> Result<()> {
        let d = tempfile::tempdir()?;
        std::fs::write(d.path().join("a.onnx"), b"abc")?;
        let e = ModelEntry {
            id: "x".into(),
            version: "1".into(),
            role: Role::Vad,
            kind: "silero".into(),
            license: "MIT".into(),
            attribution: None,
            cluster_threshold: None,
            archive: None,
            tiers: vec![Tier::A],
            fallback_tiers: vec![],
            languages: vec![],
            platforms: vec![],
            files: vec![ModelFile {
                path: "a.onnx".into(),
                url: String::new(),
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
                size: 3,
                member: None,
            }],
        };
        verify_installed(&e, d.path())?;
        std::fs::write(d.path().join("a.onnx"), b"abd")?;
        assert!(verify_installed(&e, d.path()).is_err());
        Ok(())
    }
}

#[cfg(test)]
mod bundled {
    use super::*;

    #[test]
    fn bundled_manifest_is_well_formed() -> std::result::Result<(), serde_json::Error> {
        let m: Manifest =
            serde_json::from_str(include_str!("../../../models/manifest/models.json"))?;
        assert_eq!(m.schema, 1);
        for e in &m.models {
            assert!(!e.files.is_empty(), "{}", e.id);
            if let Some(a) = &e.archive {
                assert_eq!(a.sha256.len(), 64, "{}", e.id);
                assert!(a.url.starts_with("https://") && a.url.ends_with(".tar.bz2"));
            }
            for f in &e.files {
                assert!(
                    f.member.is_none() || e.archive.is_some(),
                    "{}/{}",
                    e.id,
                    f.path
                );
                assert_eq!(f.sha256.len(), 64, "{}/{}", e.id, f.path);
                assert!(f.url.starts_with("https://"), "{}", f.url);
                assert!(f.size > 0);
            }
        }
        // Parakeet's tiers also install Moonshine base as its fallback.
        for tier in [Tier::B, Tier::C] {
            let ids: Vec<&str> = defaults_for(&m, tier, "en")
                .iter()
                .map(|e| e.id.as_str())
                .collect();
            assert!(
                ids.contains(&"parakeet-tdt-0.6b-v3-int8")
                    && ids.contains(&"moonshine-base-en-int8")
            );
        }
        // The Neural Engine model only on Apple Silicon, next to ONNX.
        let ane = "parakeet-tdt-0.6b-v3-coreml";
        for tier in [Tier::B, Tier::C] {
            let on = |p: &str| -> Vec<String> {
                defaults_for_platform(&m, tier, "en", p)
                    .iter()
                    .map(|e| e.id.clone())
                    .collect()
            };
            let mac = on("macos-aarch64");
            assert!(mac.iter().any(|i| i == ane), "{mac:?}");
            assert!(mac.iter().any(|i| i == "parakeet-tdt-0.6b-v3-int8"));
            for p in ["linux-x86_64", "windows-x86_64", "macos-x86_64"] {
                assert!(!on(p).iter().any(|i| i == ane), "{p}");
            }
        }
        assert!(!defaults_for_platform(&m, Tier::A, "en", "macos-aarch64")
            .iter()
            .any(|e| e.id == ane));
        for tier in [Tier::A, Tier::B, Tier::C] {
            let roles: Vec<Role> = defaults_for(&m, tier, "en")
                .iter()
                .map(|e| e.role)
                .collect();
            for r in [
                Role::Vad,
                Role::FinalAsr,
                Role::Segmentation,
                Role::Embedding,
                Role::Llm,
            ] {
                assert!(roles.contains(&r), "{tier:?} lacks {r:?}");
            }
        }
        Ok(())
    }
}

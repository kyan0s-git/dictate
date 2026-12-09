//! Model installer (SPEC §11.2): resumable HTTP range downloads into
//! `models/<id>/<file>.part`, SHA-256 and size verification, atomic rename,
//! then `model.json` is written last, so a model is only ever "installed"
//! once every file has been verified.

use dictate_core::{DictateError, Result};
use dictate_worker::models::{Manifest, ModelEntry, ModelFile};
use dictate_worker::paths::AppPaths;

use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The manifest shipped inside the (signed) application binary.
pub const BUNDLED_MANIFEST: &str = include_str!("../../../models/manifest/models.json");

pub fn bundled_manifest() -> Result<Manifest> {
    serde_json::from_str(BUNDLED_MANIFEST)
        .map_err(|e| DictateError::Model(format!("bundled manifest: {e}")))
}

/// Byte source. `offset` is where to resume; the implementation writes the
/// remaining bytes to `out` and returns how many it wrote.
pub trait Fetch: Sync {
    fn fetch(
        &self,
        url: &str,
        offset: u64,
        out: &mut dyn Write,
        cancel: &AtomicBool,
    ) -> Result<u64>;
}

/// HTTPS fetcher. Uses the OS trust store (works behind TLS-inspecting
/// enterprise proxies whose CA is installed system-wide).
pub struct HttpFetch {
    agent: ureq::Agent,
}

impl Default for HttpFetch {
    fn default() -> Self {
        let mut b = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(Duration::from_secs(60))
            .user_agent("dictate-model-installer");
        if let Ok(v) = std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy")) {
            if let Ok(p) = ureq::Proxy::new(v) {
                b = b.proxy(p);
            }
        }
        Self { agent: b.build() }
    }
}

impl Fetch for HttpFetch {
    fn fetch(
        &self,
        url: &str,
        offset: u64,
        out: &mut dyn Write,
        cancel: &AtomicBool,
    ) -> Result<u64> {
        let net = |e: &dyn std::fmt::Display| DictateError::Network(format!("download: {e}"));
        let mut req = self.agent.get(url);
        if offset > 0 {
            req = req.set("Range", &format!("bytes={offset}-"));
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(416, _)) => return Ok(0),
            Err(e) => return Err(net(&e)),
        };
        if offset > 0 && resp.status() != 206 {
            return Err(DictateError::Network(
                "server does not support resume".into(),
            ));
        }
        let mut r = resp.into_reader();
        let mut buf = vec![0u8; 256 * 1024];
        let mut n = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(DictateError::Cancelled);
            }
            let k = r.read(&mut buf).map_err(|e| net(&e))?;
            if k == 0 {
                break;
            }
            out.write_all(&buf[..k])?;
            n += k as u64;
        }
        Ok(n)
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct InstallProgress {
    pub done_bytes: u64,
    pub total_bytes: u64,
}

fn hash_file(p: &Path) -> Result<String> {
    dictate_worker::models::sha256_file(p)
}

/// Download and verify one model. Safe to call again after a crash or
/// cancellation: completed files are kept, partial ones resume.
pub fn install(
    paths: &AppPaths,
    entry: &ModelEntry,
    fetch: &dyn Fetch,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(InstallProgress),
) -> Result<()> {
    if entry.id.is_empty() || entry.id.contains("..") || entry.id.contains(['/', '\\']) {
        return Err(DictateError::Model("invalid model id".into()));
    }
    let unsafe_path = |p: &str| p.contains("..") || Path::new(p).is_absolute();
    if entry
        .files
        .iter()
        .chain(&entry.archive)
        .any(|f| unsafe_path(&f.path))
    {
        return Err(DictateError::Model(format!("{}: unsafe path", entry.id)));
    }
    let dir = paths.model_dir(&entry.id);
    std::fs::create_dir_all(&dir)?;
    let total = entry.download_size();
    // An archive needs room for itself and its unpacked files at once.
    let room = total + entry.archive.as_ref().map_or(0, |_| entry.total_size());
    let need = room.saturating_sub(already_present(&dir, entry));
    let free = dictate_audio::spool::free_space(&dir)?;
    if free < need + 512 * 1024 * 1024 {
        return Err(DictateError::DiskFull);
    }
    let valid = |f: &ModelFile| -> Result<bool> {
        let dest = dir.join(&f.path);
        Ok(dest.exists()
            && std::fs::metadata(&dest)?.len() == f.size
            && hash_file(&dest)?.eq_ignore_ascii_case(&f.sha256))
    };
    let mut done = 0u64;
    let mut from_archive: Vec<&ModelFile> = Vec::new();
    for f in &entry.files {
        if valid(f)? {
            if f.member.is_none() {
                done += f.size;
            }
            continue;
        }
        if f.member.is_some() {
            from_archive.push(f);
            continue;
        }
        download(&dir, &entry.id, f, fetch, cancel, done, total, progress)?;
        done += f.size;
    }
    match (&entry.archive, from_archive.is_empty()) {
        (_, true) => {}
        (None, false) => {
            return Err(DictateError::Model(format!(
                "{}: files listed in an archive, but no archive",
                entry.id
            )))
        }
        (Some(ar), false) => {
            let path = download(&dir, &entry.id, ar, fetch, cancel, done, total, progress)?;
            let res = unpack(&path, &dir, &entry.id, &from_archive);
            std::fs::remove_file(&path)?;
            res?;
        }
    }
    progress(InstallProgress {
        done_bytes: total,
        total_bytes: total,
    });
    let json =
        serde_json::to_vec_pretty(entry).map_err(|e| DictateError::Internal(e.to_string()))?;
    let tmp = dir.join("model.json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(tmp, dir.join("model.json"))?;
    Ok(())
}

fn part_path(dest: &Path) -> std::path::PathBuf {
    dest.with_file_name(format!(
        "{}.part",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("file")
    ))
}

/// Download `f` into `dir` (resuming a `.part`), verify size and SHA-256,
/// and return its final path. `base` bytes of `total` are already done.
#[allow(clippy::too_many_arguments)]
fn download(
    dir: &Path,
    id: &str,
    f: &ModelFile,
    fetch: &dyn Fetch,
    cancel: &AtomicBool,
    base: u64,
    total: u64,
    progress: &mut dyn FnMut(InstallProgress),
) -> Result<std::path::PathBuf> {
    let dest = dir.join(&f.path);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let part = part_path(&dest);
    let mut attempts = 0;
    loop {
        attempts += 1;
        let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if have > f.size {
            std::fs::remove_file(&part)?;
            continue;
        }
        if have == f.size {
            break;
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part)?;
        let mut w = ProgressWriter {
            inner: &mut out,
            n: have,
            base,
            total,
            progress: &mut *progress,
        };
        match fetch.fetch(&f.url, have, &mut w, cancel) {
            Ok(_) => {
                out.sync_all()?;
                if std::fs::metadata(&part)?.len() >= f.size {
                    break;
                }
            }
            Err(DictateError::Cancelled) => return Err(DictateError::Cancelled),
            Err(e) if attempts < 5 => {
                tracing::warn!(code = %e.code(), attempts, "download interrupted; resuming");
                std::thread::sleep(Duration::from_millis(500 * attempts));
            }
            Err(e) => return Err(e),
        }
        if attempts >= 5 {
            return Err(DictateError::Network(format!(
                "{}: download incomplete",
                f.path
            )));
        }
    }
    let got = hash_file(&part)?;
    if !got.eq_ignore_ascii_case(&f.sha256) || std::fs::metadata(&part)?.len() != f.size {
        std::fs::remove_file(&part)?;
        return Err(DictateError::Model(format!(
            "{id}: {} failed verification and was discarded",
            f.path
        )));
    }
    std::fs::rename(&part, &dest)?;
    Ok(dest)
}

/// Extract `files` (by their `member` path) from a `.tar.bz2`, verifying
/// each. Only the listed members are written, to their own paths.
fn unpack(archive: &Path, dir: &Path, id: &str, files: &[&ModelFile]) -> Result<()> {
    let norm = |p: &str| p.trim_start_matches("./").to_string();
    let mut left: Vec<&ModelFile> = files.to_vec();
    let reader =
        bzip2::read::MultiBzDecoder::new(std::io::BufReader::new(std::fs::File::open(archive)?));
    let bad = |e: std::io::Error| DictateError::Model(format!("{id}: unreadable archive: {e}"));
    let mut tar = tar::Archive::new(reader);
    for item in tar.entries().map_err(bad)? {
        let mut item = item.map_err(bad)?;
        let name = norm(&item.path().map_err(bad)?.to_string_lossy());
        let Some(k) = left
            .iter()
            .position(|f| f.member.as_deref().map(norm).as_deref() == Some(name.as_str()))
        else {
            continue;
        };
        let f = left.swap_remove(k);
        let dest = dir.join(&f.path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let part = part_path(&dest);
        let mut out = std::fs::File::create(&part)?;
        std::io::copy(&mut (&mut item).take(f.size + 1), &mut out)?;
        out.sync_all()?;
        if std::fs::metadata(&part)?.len() != f.size
            || !hash_file(&part)?.eq_ignore_ascii_case(&f.sha256)
        {
            std::fs::remove_file(&part)?;
            return Err(DictateError::Model(format!(
                "{id}: {} failed verification and was discarded",
                f.path
            )));
        }
        std::fs::rename(&part, &dest)?;
        if left.is_empty() {
            return Ok(());
        }
    }
    Err(DictateError::Model(format!(
        "{id}: archive lacks {}",
        left.iter()
            .filter_map(|f| f.member.as_deref())
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

fn already_present(dir: &Path, entry: &ModelEntry) -> u64 {
    entry
        .files
        .iter()
        .chain(&entry.archive)
        .map(|f| {
            let p = dir.join(&f.path);
            let part = p.with_file_name(format!(
                "{}.part",
                p.file_name().and_then(|n| n.to_str()).unwrap_or("")
            ));
            std::fs::metadata(&p)
                .or_else(|_| std::fs::metadata(&part))
                .map(|m| m.len().min(f.size))
                .unwrap_or(0)
        })
        .sum()
}

/// Remove an installed model.
pub fn uninstall(paths: &AppPaths, id: &str) -> Result<()> {
    if id.is_empty() || id.contains("..") || id.contains('/') || id.contains('\\') {
        return Err(DictateError::Model("invalid model id".into()));
    }
    let dir = paths.model_dir(id);
    if dir.exists() {
        // Remove the marker first so a half-deleted model is never loaded.
        let _ = std::fs::remove_file(dir.join("model.json"));
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

struct ProgressWriter<'a> {
    inner: &'a mut dyn Write,
    n: u64,
    base: u64,
    total: u64,
    progress: &'a mut dyn FnMut(InstallProgress),
}

impl Write for ProgressWriter<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let k = self.inner.write(b)?;
        let before = self.n / (4 << 20);
        self.n += k as u64;
        if self.n / (4 << 20) != before {
            (self.progress)(InstallProgress {
                done_bytes: self.base + self.n,
                total_bytes: self.total,
            });
        }
        Ok(k)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_worker::models::Role;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::AtomicUsize;

    /// Serves fixed bytes; fails once after `fail_after` bytes to exercise resume.
    struct Fake {
        data: Vec<u8>,
        fail_after: Option<usize>,
        calls: AtomicUsize,
    }

    impl Fetch for Fake {
        fn fetch(
            &self,
            _url: &str,
            offset: u64,
            out: &mut dyn Write,
            _c: &AtomicBool,
        ) -> Result<u64> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let rest = &self.data[offset as usize..];
            if call == 0 {
                if let Some(k) = self.fail_after {
                    out.write_all(&rest[..k])?;
                    return Err(DictateError::Network("reset".into()));
                }
            }
            out.write_all(rest)?;
            Ok(rest.len() as u64)
        }
    }

    fn entry(data: &[u8]) -> ModelEntry {
        ModelEntry {
            id: "tiny".into(),
            version: "1".into(),
            role: Role::Vad,
            kind: "silero".into(),
            license: "MIT".into(),
            attribution: None,
            cluster_threshold: None,
            archive: None,
            tiers: vec![dictate_core::Tier::A],
            fallback_tiers: vec![],
            languages: vec![],
            platforms: vec![],
            files: vec![ModelFile {
                path: "m.onnx".into(),
                url: "https://x/m.onnx".into(),
                sha256: hex::encode(Sha256::digest(data)),
                size: data.len() as u64,
                member: None,
            }],
        }
    }

    #[test]
    fn resumes_and_verifies() -> Result<()> {
        let d = tempfile::tempdir()?;
        let paths = AppPaths::new(d.path());
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let e = entry(&data);
        let f = Fake {
            data: data.clone(),
            fail_after: Some(30_000),
            calls: AtomicUsize::new(0),
        };
        let mut last = None;
        install(&paths, &e, &f, &AtomicBool::new(false), &mut |p| {
            last = Some(p)
        })?;
        assert_eq!(f.calls.load(Ordering::SeqCst), 2, "resumed once");
        assert_eq!(std::fs::read(paths.model_dir("tiny").join("m.onnx"))?, data);
        assert!(paths.model_dir("tiny").join("model.json").exists());
        assert_eq!(last.map(|p| p.done_bytes), Some(100_000));
        // Re-install is a no-op.
        install(&paths, &e, &f, &AtomicBool::new(false), &mut |_| {})?;
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
        uninstall(&paths, "tiny")?;
        assert!(!paths.model_dir("tiny").exists());
        Ok(())
    }

    fn tar_bz2(members: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, data) in members {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            tar.append_data(&mut h, name, *data)?;
        }
        let raw = tar.into_inner()?;
        let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        bz.write_all(&raw)?;
        Ok(bz.finish()?)
    }

    #[test]
    fn unpacks_files_from_an_archive() -> Result<()> {
        let d = tempfile::tempdir()?;
        let paths = AppPaths::new(d.path());
        let (a, b): (&[u8], &[u8]) = (b"enroll weights", b"chunk weights!");
        let ar = tar_bz2(&[
            ("pkg/README.md", b"hi"),
            ("pkg/enroll.onnx", a),
            ("pkg/chunk.onnx", b),
        ])?;
        let file = |path: &str, data: &[u8]| ModelFile {
            path: path.into(),
            url: "https://x/pkg.tar.bz2".into(),
            sha256: hex::encode(Sha256::digest(data)),
            size: data.len() as u64,
            member: Some(format!("pkg/{path}")),
        };
        let mut e = entry(b"unused");
        e.files = vec![file("enroll.onnx", a), file("chunk.onnx", b)];
        e.archive = Some(ModelFile {
            path: "pkg.tar.bz2".into(),
            url: "https://x/pkg.tar.bz2".into(),
            sha256: hex::encode(Sha256::digest(&ar)),
            size: ar.len() as u64,
            member: None,
        });
        let f = Fake {
            data: ar,
            fail_after: Some(10),
            calls: AtomicUsize::new(0),
        };
        install(&paths, &e, &f, &AtomicBool::new(false), &mut |_| {})?;
        let dir = paths.model_dir("tiny");
        assert_eq!(std::fs::read(dir.join("enroll.onnx"))?, a);
        assert_eq!(std::fs::read(dir.join("chunk.onnx"))?, b);
        assert!(!dir.join("pkg.tar.bz2").exists() && !dir.join("README.md").exists());
        // Installed: nothing is fetched again.
        let calls = f.calls.load(Ordering::SeqCst);
        install(&paths, &e, &f, &AtomicBool::new(false), &mut |_| {})?;
        assert_eq!(f.calls.load(Ordering::SeqCst), calls);
        // A member that does not match its checksum is rejected.
        std::fs::remove_dir_all(&dir)?;
        e.files[1].sha256 = hex::encode(Sha256::digest(b"other"));
        assert!(install(&paths, &e, &f, &AtomicBool::new(false), &mut |_| {}).is_err());
        assert!(!dir.join("chunk.onnx").exists() && !dir.join("model.json").exists());
        Ok(())
    }

    #[test]
    fn rejects_tampered_download() -> Result<()> {
        let d = tempfile::tempdir()?;
        let paths = AppPaths::new(d.path());
        let e = entry(b"genuine");
        let f = Fake {
            data: b"evil!!!".to_vec(),
            fail_after: None,
            calls: AtomicUsize::new(0),
        };
        assert!(install(&paths, &e, &f, &AtomicBool::new(false), &mut |_| {}).is_err());
        assert!(!paths.model_dir("tiny").join("model.json").exists());
        assert!(!paths.model_dir("tiny").join("m.onnx").exists());
        Ok(())
    }

    #[test]
    fn bundled_manifest_parses() -> Result<()> {
        assert!(bundled_manifest()?.models.len() >= 5);
        Ok(())
    }

    #[test]
    fn attribution_licences_carry_attribution() -> Result<()> {
        for m in bundled_manifest()?.models {
            if m.license.starts_with("CC-BY") {
                let a = m.attribution.unwrap_or_default();
                assert!(
                    a.contains(&m.license) && a.contains("http"),
                    "{} needs a CC-BY attribution with licence and source",
                    m.id
                );
            }
        }
        Ok(())
    }
}

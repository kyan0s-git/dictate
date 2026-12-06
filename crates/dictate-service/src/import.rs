//! File import (SPEC §4.5): decode any common audio/video container with
//! symphonia, mix to mono, resample to 16 kHz and write an encrypted spool.
//! The session is only journalled as imported once the spool is complete,
//! so a crash mid-import leaves nothing half-done in the library.

use crate::service::Service;
use dictate_audio::dsp;
use dictate_audio::resample::StreamResampler;
use dictate_audio::spool::{SpoolWriter, SyncPolicy};
use dictate_core::{DictateError, Result, SessionId, SessionSource, Transition};
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymErr;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

pub const EXTENSIONS: &[&str] = &[
    "wav", "mp3", "m4a", "mp4", "aac", "flac", "ogg", "oga", "opus", "webm", "mov",
];

fn bad(m: impl std::fmt::Display) -> DictateError {
    DictateError::Device(format!("import: {m}"))
}

/// Decode `path` and stream 16 kHz mono f32 blocks to `sink`.
/// Returns (source sample rate, samples delivered).
pub fn decode_to_16k(
    path: &Path,
    mut sink: impl FnMut(&[f32]) -> Result<()>,
) -> Result<(u32, u64)> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| bad(format!("unsupported or damaged file ({e})")))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL && t.codec_params.sample_rate.is_some())
        .ok_or_else(|| bad("no audio track"))?;
    let track_id = track.id;
    let rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| bad("unknown sample rate"))?;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| bad(format!("codec not supported ({e})")))?;
    let mut rs = StreamResampler::new(rate, 16_000)?;
    let mut delivered = 0u64;
    let mut buf: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymErr::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymErr::ResetRequired) => break,
            Err(e) => return Err(bad(e)),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            // Skip corrupt packets rather than failing the whole import.
            Err(SymErr::DecodeError(e)) => {
                tracing::warn!(error = e, "skipping undecodable packet");
                continue;
            }
            Err(e) => return Err(bad(e)),
        };
        let spec = *decoded.spec();
        let chans = spec.channels.count().max(1);
        let sb = match &mut buf {
            Some(b) if b.capacity() >= decoded.capacity() * chans => b,
            _ => buf.insert(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec)),
        };
        sb.copy_interleaved_ref(decoded);
        let mono = dsp::downmix(sb.samples(), chans);
        let out = rs.push(&mono)?;
        delivered += out.len() as u64;
        sink(&out)?;
    }
    let tail = rs.finish()?;
    delivered += tail.len() as u64;
    sink(&tail)?;
    if delivered == 0 {
        return Err(bad("file contains no audio"));
    }
    Ok((rate, delivered))
}

/// Import a file into `workspace_id`. Returns the session to finalise.
pub fn import_file(svc: &Service, workspace_id: &str, path: &Path) -> Result<SessionId> {
    let title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Imported recording")
        .to_string();
    let row = svc
        .store()?
        .create_session(workspace_id, &title, SessionSource::Import)?;
    let id = row.id;
    let result = (|| -> Result<u64> {
        let key = svc.store()?.session_key(id)?;
        let mut w = SpoolWriter::create(
            &svc.paths.spool(id),
            &key,
            *id.0.as_bytes(),
            1,
            16_000,
            SyncPolicy::Interval(std::time::Duration::from_secs(5)),
        )?;
        let (_, n) = decode_to_16k(path, |b| w.write(&dsp::f32_to_i16(b)))?;
        w.finish()?;
        Ok(n)
    })();
    match result {
        Ok(n) => {
            let mut st = svc.store()?;
            st.update_session_meta(id, None, None, Some((n * 1000 / 16_000) as i64))?;
            st.transition(id, Transition::Import, serde_json::json!({ "file": title }))?;
            st.audit("user", "session.import", &id.to_string())?;
            Ok(id)
        }
        Err(e) => {
            let _ = svc.delete_session(id);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_core::SessionState;
    use dictate_crypto::Key;
    use dictate_worker::paths::AppPaths;

    #[test]
    fn imports_a_stereo_44k_wav() -> Result<()> {
        let d = tempfile::tempdir()?;
        let svc = Service::open(AppPaths::new(d.path().join("lib")), Key::generate())?;
        let ws = svc.store()?.ensure_default_workspace()?;
        // 2 s stereo 44.1 kHz.
        let frames = 88_200usize;
        let mut pcm = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = ((i as f32 * 0.05).sin() * 8000.0) as i16;
            pcm.push(s);
            pcm.push(s);
        }
        let mut wav = crate::service::wav_bytes(&pcm, 44_100);
        // Patch header to stereo: channels, byte rate, block align.
        wav[22..24].copy_from_slice(&2u16.to_le_bytes());
        wav[28..32].copy_from_slice(&(44_100u32 * 4).to_le_bytes());
        wav[32..34].copy_from_slice(&4u16.to_le_bytes());
        let f = d.path().join("Lecture 3.wav");
        std::fs::write(&f, wav)?;

        let id = import_file(&svc, &ws.id, &f)?;
        let row = svc.store()?.session(id)?;
        assert_eq!(row.title, "Lecture 3");
        assert_eq!(row.state, SessionState::Finalizing);
        assert!(
            (1_950..=2_050).contains(&row.duration_ms),
            "{}",
            row.duration_ms
        );

        let junk = d.path().join("junk.mp3");
        std::fs::write(&junk, b"not audio at all")?;
        assert!(import_file(&svc, &ws.id, &junk).is_err());
        assert_eq!(
            svc.store()?.list_sessions(None)?.len(),
            1,
            "failed import leaves nothing behind"
        );
        Ok(())
    }
}

//! Lossless chunk codec for the spool. Each spool chunk is one self-contained
//! FLAC stream so any chunk can be decoded on its own after a crash.

use dictate_core::{DictateError, Result};

const BLOCK: usize = 4096;

/// Payload = frames u32 (LE) || FLAC stream. The encoder works on whole
/// blocks, so input is zero-padded to a block multiple and the true frame
/// count is stored so decoding is exact.
pub fn encode(interleaved: &[i16], channels: u8, rate: u32) -> Result<Vec<u8>> {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;
    let ch = usize::from(channels.max(1));
    let frames = interleaved.len() / ch;
    let frames_u32 =
        u32::try_from(frames).map_err(|_| DictateError::Internal("chunk too long".into()))?;
    let mut out = frames_u32.to_le_bytes().to_vec();
    if frames == 0 {
        return Ok(out);
    }
    let padded_frames = frames.div_ceil(BLOCK) * BLOCK;
    let mut samples: Vec<i32> = Vec::with_capacity(padded_frames * ch);
    samples.extend(interleaved[..frames * ch].iter().map(|&s| i32::from(s)));
    samples.resize(padded_frames * ch, 0);
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|e| DictateError::Internal(format!("flac config: {e:?}")))?;
    let source = flacenc::source::MemSource::from_samples(
        &samples,
        usize::from(channels),
        16,
        rate as usize,
    );
    let stream = flacenc::encode_with_fixed_block_size(&config, source, BLOCK)
        .map_err(|e| DictateError::Internal(format!("flac encode: {e:?}")))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| DictateError::Internal(format!("flac write: {e:?}")))?;
    out.extend_from_slice(sink.as_slice());
    Ok(out)
}

/// Returns interleaved samples.
pub fn decode(payload: &[u8]) -> Result<Vec<i16>> {
    let fb: [u8; 4] = payload
        .get(..4)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| DictateError::Storage("flac payload too short".into()))?;
    let frames = u32::from_le_bytes(fb) as usize;
    if frames == 0 {
        return Ok(Vec::new());
    }
    let mut reader = claxon::FlacReader::new(std::io::Cursor::new(&payload[4..]))
        .map_err(|e| DictateError::Storage(format!("flac decode: {e}")))?;
    let ch = reader.streaminfo().channels as usize;
    let mut out = Vec::with_capacity(frames * ch);
    for s in reader.samples() {
        let s = s.map_err(|e| DictateError::Storage(format!("flac decode: {e}")))?;
        out.push(s.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16);
    }
    if out.len() < frames * ch {
        return Err(DictateError::Storage(
            "flac payload shorter than declared".into(),
        ));
    }
    out.truncate(frames * ch);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_roundtrip() -> Result<()> {
        let x: Vec<i16> = (0..32_000)
            .map(|i| ((i as f32 * 0.05).sin() * 8000.0) as i16)
            .collect();
        let enc = encode(&x, 2, 16_000)?;
        assert!(enc.len() < x.len() * 2, "flac should compress a sine");
        assert_eq!(decode(&enc)?, x);
        for n in [0usize, 1, 100, 4096, 5000] {
            let y: Vec<i16> = (0..n).map(|i| (i % 300) as i16).collect();
            assert_eq!(decode(&encode(&y, 1, 16_000)?)?, y);
        }
        Ok(())
    }
}

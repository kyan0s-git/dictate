//! Warm storage: 16 kHz mono Ogg Opus (RFC 7845), encrypted in 64 KiB chunks
//! with the STREAM construction (SPEC §7.2).

use dictate_core::{DictateError, Result};
use dictate_crypto::stream::{StreamOpener, StreamSealer, NONCE_PREFIX_LEN};
use dictate_crypto::Key;
use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};
use std::io::Cursor;

const RATE: u32 = 16_000;
const FRAME: usize = 320; // 20 ms at 16 kHz
const PRE_SKIP_48K: u16 = 312;
const SERIAL: u32 = 0x4443_5450; // "DCTP"
const ENC_MAGIC: &[u8; 8] = b"DCTOPUS1";
const ENC_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpusQuality {
    /// 16 kbps, ~7.2 MB/h.
    Saver,
    /// 24 kbps, ~10.8 MB/h (default).
    Standard,
    /// 32 kbps; used when the spool must economise disk.
    High,
}

impl OpusQuality {
    pub fn bitrate(self) -> i32 {
        match self {
            Self::Saver => 16_000,
            Self::Standard => 24_000,
            Self::High => 32_000,
        }
    }
}

fn op_err(e: impl std::fmt::Display) -> DictateError {
    DictateError::Internal(format!("opus: {e}"))
}

/// Encode mono 16 kHz PCM to an Ogg Opus byte stream.
pub fn encode_ogg_opus(pcm: &[i16], quality: OpusQuality) -> Result<Vec<u8>> {
    let mut enc =
        opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip).map_err(op_err)?;
    enc.set_bitrate(opus::Bitrate::Bits(quality.bitrate()))
        .map_err(op_err)?;

    let mut out = Vec::with_capacity(pcm.len() / 8);
    {
        let mut w = PacketWriter::new(Cursor::new(&mut out));
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1); // version
        head.push(1); // channels
        head.extend_from_slice(&PRE_SKIP_48K.to_le_bytes());
        head.extend_from_slice(&RATE.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0); // mapping family
        w.write_packet(head, SERIAL, PacketWriteEndInfo::EndPage, 0)
            .map_err(op_err)?;
        let vendor = b"dictate";
        let mut tags = Vec::new();
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes());
        w.write_packet(tags, SERIAL, PacketWriteEndInfo::EndPage, 0)
            .map_err(op_err)?;

        let frames = pcm.len().div_ceil(FRAME).max(1);
        let mut buf = [0u8; 4000];
        let mut frame = [0i16; FRAME];
        for i in 0..frames {
            let start = i * FRAME;
            let end = (start + FRAME).min(pcm.len());
            frame.fill(0);
            if start < end {
                frame[..end - start].copy_from_slice(&pcm[start..end]);
            }
            let n = enc.encode(&frame, &mut buf).map_err(op_err)?;
            let last = i + 1 == frames;
            let granule = if last {
                u64::from(PRE_SKIP_48K) + pcm.len() as u64 * 3
            } else {
                u64::from(PRE_SKIP_48K) + ((i + 1) * FRAME) as u64 * 3
            };
            let info = if last {
                PacketWriteEndInfo::EndStream
            } else if (i + 1) % 50 == 0 {
                PacketWriteEndInfo::EndPage // one page per second for seeking
            } else {
                PacketWriteEndInfo::NormalPacket
            };
            w.write_packet(buf[..n].to_vec(), SERIAL, info, granule)
                .map_err(op_err)?;
        }
    }
    Ok(out)
}

/// Decode an Ogg Opus stream produced by [`encode_ogg_opus`] back to 16 kHz.
pub fn decode_ogg_opus(bytes: &[u8]) -> Result<Vec<i16>> {
    let mut r = PacketReader::new(Cursor::new(bytes));
    let mut dec = opus::Decoder::new(RATE, opus::Channels::Mono).map_err(op_err)?;
    let mut out = Vec::new();
    let mut idx = 0usize;
    let mut final_granule = None;
    let mut buf = vec![0i16; 5760];
    while let Some(p) = r.read_packet().map_err(op_err)? {
        idx += 1;
        if idx <= 2 {
            continue; // OpusHead, OpusTags
        }
        let n = dec.decode(&p.data, &mut buf, false).map_err(op_err)?;
        out.extend_from_slice(&buf[..n]);
        if p.last_in_stream() {
            final_granule = Some(p.absgp_page());
        }
    }
    let skip = usize::from(PRE_SKIP_48K) / 3;
    let total = final_granule.map(|g| (g.saturating_sub(u64::from(PRE_SKIP_48K)) / 3) as usize);
    let mut pcm: Vec<i16> = out.into_iter().skip(skip).collect();
    if let Some(t) = total {
        pcm.resize(t, 0);
    }
    Ok(pcm)
}

/// Encrypt any byte stream in 64 KiB STREAM chunks.
/// Format: magic(8) | prefix(19) | (len u32 | ciphertext)*
pub fn seal_file_bytes(key: &Key, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let mut s = StreamSealer::new(key);
    let mut out = Vec::with_capacity(plaintext.len() + plaintext.len() / ENC_CHUNK * 20 + 64);
    out.extend_from_slice(ENC_MAGIC);
    out.extend_from_slice(&s.prefix());
    let chunks: Vec<&[u8]> = if plaintext.is_empty() {
        vec![&[][..]]
    } else {
        plaintext.chunks(ENC_CHUNK).collect()
    };
    let n = chunks.len();
    for (i, c) in chunks.into_iter().enumerate() {
        let ct = s.seal(c, aad, i + 1 == n)?;
        out.extend_from_slice(&(ct.len() as u32).to_le_bytes());
        out.extend_from_slice(&ct);
    }
    Ok(out)
}

pub fn open_file_bytes(key: &Key, sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let bad = || DictateError::Crypto("encrypted file is damaged".into());
    if sealed.len() < 8 + NONCE_PREFIX_LEN || &sealed[..8] != ENC_MAGIC {
        return Err(bad());
    }
    let mut prefix = [0u8; NONCE_PREFIX_LEN];
    prefix.copy_from_slice(&sealed[8..8 + NONCE_PREFIX_LEN]);
    let mut o = StreamOpener::new(key, prefix);
    let mut pos = 8 + NONCE_PREFIX_LEN;
    let mut out = Vec::new();
    while pos < sealed.len() {
        let lb: [u8; 4] = sealed
            .get(pos..pos + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(bad)?;
        let len = u32::from_le_bytes(lb) as usize;
        pos += 4;
        let ct = sealed.get(pos..pos + len).ok_or_else(bad)?;
        out.extend(o.open(ct, aad)?.plaintext);
        pos += len;
    }
    if !o.is_finished() {
        return Err(DictateError::Crypto("encrypted file is truncated".into()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speechlike(n: usize) -> Vec<i16> {
        (0..n)
            .map(|i| {
                let t = i as f32 / 16_000.0;
                ((t * 220.0 * std::f32::consts::TAU).sin() * 5000.0
                    + (t * 660.0 * std::f32::consts::TAU).sin() * 2000.0) as i16
            })
            .collect()
    }

    #[test]
    fn opus_roundtrip_preserves_length_and_is_small() -> Result<()> {
        let pcm = speechlike(16_000 * 3 + 123);
        let ogg = encode_ogg_opus(&pcm, OpusQuality::Standard)?;
        // 3 s at 24 kbps ≈ 9 KB plus overhead.
        assert!(ogg.len() < 14_000, "size {}", ogg.len());
        let back = decode_ogg_opus(&ogg)?;
        assert_eq!(back.len(), pcm.len());
        Ok(())
    }

    #[test]
    fn sealed_file_roundtrip_and_truncation() -> Result<()> {
        let k = Key::generate();
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let s = seal_file_bytes(&k, &data, b"sess")?;
        assert_eq!(open_file_bytes(&k, &s, b"sess")?, data);
        let cut = &s[..s.len() - 100];
        assert!(open_file_bytes(&k, cut, b"sess").is_err());
        Ok(())
    }
}

//! Crash-safe, encrypted, append-only spool (SPEC §4.3).
//!
//! ```text
//! file   = header || chunk*
//! header = "DCTSPOOL" | version u16 | session_id [16] | channels u8 | rate u32
//!          | key_id [16] | nonce_prefix [19]                      (66 bytes, LE)
//! chunk  = len u32 | seq u64 | t_start_frames u64 | AEAD(FLAC frames ≈ 1 s)
//! ```
//! * Each chunk is sealed in the STREAM construction, so reordering and
//!   truncation are detectable; the final chunk of a cleanly closed spool has
//!   the `last` flag set.
//! * After every chunk the file is `fdatasync`ed (configurable), bounding
//!   loss on power failure to about one chunk.
//! * [`recover`] scans from the header, keeps every chunk that authenticates,
//!   quarantines (skips) damaged chunks in the middle and truncates a torn
//!   tail. It never needs user action.

use crate::flac;
use dictate_core::{DictateError, Result};
use dictate_crypto::stream::{StreamOpener, StreamSealer, NONCE_PREFIX_LEN};
use dictate_crypto::Key;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const MAGIC: &[u8; 8] = b"DCTSPOOL";
pub const VERSION: u16 = 1;
pub const HEADER_LEN: usize = 8 + 2 + 16 + 1 + 4 + 16 + NONCE_PREFIX_LEN;
const CHUNK_HEADER_LEN: usize = 4 + 8 + 8;
const MAX_CHUNK_BYTES: u32 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpoolHeader {
    pub session_id: [u8; 16],
    pub channels: u8,
    pub rate: u32,
    pub key_id: [u8; 16],
    pub nonce_prefix: [u8; NONCE_PREFIX_LEN],
}

impl SpoolHeader {
    fn to_bytes(self) -> [u8; HEADER_LEN] {
        let mut b = [0u8; HEADER_LEN];
        let mut o = 0;
        let mut put = |src: &[u8]| {
            b[o..o + src.len()].copy_from_slice(src);
            o += src.len();
        };
        put(MAGIC);
        put(&VERSION.to_le_bytes());
        put(&self.session_id);
        put(&[self.channels]);
        put(&self.rate.to_le_bytes());
        put(&self.key_id);
        put(&self.nonce_prefix);
        b
    }

    fn parse(b: &[u8; HEADER_LEN]) -> Result<Self> {
        if &b[..8] != MAGIC {
            return Err(DictateError::Storage("not a spool file".into()));
        }
        let version = u16::from_le_bytes([b[8], b[9]]);
        if version != VERSION {
            return Err(DictateError::Storage(format!(
                "unsupported spool version {version}"
            )));
        }
        let mut session_id = [0u8; 16];
        session_id.copy_from_slice(&b[10..26]);
        let channels = b[26];
        let rate = u32::from_le_bytes([b[27], b[28], b[29], b[30]]);
        let mut key_id = [0u8; 16];
        key_id.copy_from_slice(&b[31..47]);
        let mut nonce_prefix = [0u8; NONCE_PREFIX_LEN];
        nonce_prefix.copy_from_slice(&b[47..47 + NONCE_PREFIX_LEN]);
        if channels == 0 || rate == 0 {
            return Err(DictateError::Storage("corrupt spool header".into()));
        }
        Ok(Self {
            session_id,
            channels,
            rate,
            key_id,
            nonce_prefix,
        })
    }
}

fn chunk_aad(session_id: &[u8; 16], seq: u64, t_start: u64) -> [u8; 32] {
    let mut a = [0u8; 32];
    a[..16].copy_from_slice(session_id);
    a[16..24].copy_from_slice(&seq.to_le_bytes());
    a[24..].copy_from_slice(&t_start.to_le_bytes());
    a
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncPolicy {
    /// fdatasync after every chunk (default).
    EveryChunk,
    /// fdatasync at most this often.
    Interval(Duration),
    /// Tests only.
    Never,
}

pub struct SpoolWriter {
    file: File,
    path: PathBuf,
    header: SpoolHeader,
    sealer: StreamSealer,
    seq: u64,
    /// Frames (samples per channel) written so far, on the session timeline.
    next_frame: u64,
    buffer: Vec<i16>,
    chunk_frames: usize,
    sync: SyncPolicy,
    last_sync: Instant,
    bytes_written: u64,
}

impl SpoolWriter {
    pub fn create(
        path: &Path,
        key: &Key,
        session_id: [u8; 16],
        channels: u8,
        rate: u32,
        sync: SyncPolicy,
    ) -> Result<Self> {
        if channels == 0 || rate == 0 {
            return Err(DictateError::Internal("invalid spool format".into()));
        }
        let sealer = StreamSealer::new(key);
        let header = SpoolHeader {
            session_id,
            channels,
            rate,
            key_id: key.id(),
            nonce_prefix: sealer.prefix(),
        };
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(&header.to_bytes())?;
        file.sync_all()?;
        sync_parent_dir(path);
        Ok(Self {
            file,
            path: path.to_path_buf(),
            header,
            sealer,
            seq: 0,
            next_frame: 0,
            buffer: Vec::new(),
            chunk_frames: rate as usize,
            sync,
            last_sync: Instant::now(),
            bytes_written: HEADER_LEN as u64,
        })
    }

    /// Re-open a spool after a crash and continue appending (e.g. the user
    /// resumes a paused recording). Runs [`recover`] first.
    pub fn resume(path: &Path, key: &Key, sync: SyncPolicy) -> Result<Self> {
        let report = recover(path, key)?;
        if report.finished {
            return Err(DictateError::Storage("spool already closed".into()));
        }
        let header = report.header;
        let sealer = StreamSealer::with_prefix(key, header.nonce_prefix, report.next_counter);
        let mut file = OpenOptions::new().write(true).open(path)?;
        let end = file.seek(SeekFrom::End(0))?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
            header,
            sealer,
            seq: report.next_seq,
            next_frame: report.end_frame,
            buffer: Vec::new(),
            chunk_frames: header.rate as usize,
            sync,
            last_sync: Instant::now(),
            bytes_written: end,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn header(&self) -> SpoolHeader {
        self.header
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// Position (frames) of the next sample on the session timeline.
    pub fn position_frames(&self) -> u64 {
        self.next_frame + (self.buffer.len() / usize::from(self.header.channels)) as u64
    }

    /// Append interleaved samples. Full chunks are sealed and synced.
    pub fn write(&mut self, interleaved: &[i16]) -> Result<()> {
        let ch = usize::from(self.header.channels);
        if !interleaved.len().is_multiple_of(ch) {
            return Err(DictateError::Internal("partial frame".into()));
        }
        self.buffer.extend_from_slice(interleaved);
        while self.buffer.len() >= self.chunk_frames * ch {
            let chunk: Vec<i16> = self.buffer.drain(..self.chunk_frames * ch).collect();
            self.write_chunk(&chunk, false)?;
        }
        Ok(())
    }

    /// Record a gap (pause, device sleep): the next chunk starts later on the
    /// timeline. Flushes buffered audio first.
    pub fn skip_frames(&mut self, frames: u64) -> Result<()> {
        self.flush()?;
        self.next_frame += frames;
        Ok(())
    }

    /// Seal whatever is buffered as a (short) chunk. Call on pause.
    pub fn flush(&mut self) -> Result<()> {
        if !self.buffer.is_empty() {
            let chunk = std::mem::take(&mut self.buffer);
            self.write_chunk(&chunk, false)?;
        }
        Ok(())
    }

    /// Clean close: writes the final (possibly empty) chunk with the `last`
    /// flag and syncs.
    pub fn finish(mut self) -> Result<PathBuf> {
        let chunk = std::mem::take(&mut self.buffer);
        self.write_chunk(&chunk, true)?;
        self.file.sync_all()?;
        Ok(self.path)
    }

    fn write_chunk(&mut self, samples: &[i16], last: bool) -> Result<()> {
        let payload = flac::encode(samples, self.header.channels, self.header.rate)?;
        let t_start = self.next_frame;
        let aad = chunk_aad(&self.header.session_id, self.seq, t_start);
        let ct = self.sealer.seal(&payload, &aad, last)?;
        let len = u32::try_from(ct.len())
            .map_err(|_| DictateError::Internal("chunk too large".into()))?;
        let mut rec = Vec::with_capacity(CHUNK_HEADER_LEN + ct.len());
        rec.extend_from_slice(&len.to_le_bytes());
        rec.extend_from_slice(&self.seq.to_le_bytes());
        rec.extend_from_slice(&t_start.to_le_bytes());
        rec.extend_from_slice(&ct);
        // One write call per chunk keeps torn writes confined to the tail.
        self.file.write_all(&rec)?;
        self.bytes_written += rec.len() as u64;
        self.seq += 1;
        self.next_frame += (samples.len() / usize::from(self.header.channels)) as u64;
        match self.sync {
            SyncPolicy::EveryChunk => self.file.sync_data()?,
            SyncPolicy::Interval(d) if self.last_sync.elapsed() >= d || last => {
                self.file.sync_data()?;
                self.last_sync = Instant::now();
            }
            _ => {}
        }
        Ok(())
    }
}

fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Ok(d) = File::open(parent) {
            let _ = d.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkInfo {
    pub seq: u64,
    pub t_start_frames: u64,
    pub offset: u64,
    pub len: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub header: SpoolHeader,
    pub chunks: Vec<ChunkInfo>,
    /// Sequence numbers that failed authentication in the middle of the file.
    pub quarantined: Vec<u64>,
    /// Bytes removed from a torn tail.
    pub truncated_bytes: u64,
    /// True if the spool was cleanly closed.
    pub finished: bool,
    pub next_seq: u64,
    pub next_counter: u32,
    pub end_frame: u64,
}

/// A decoded piece of audio on the session timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct TimedAudio {
    pub t_start_frames: u64,
    pub interleaved: Vec<i16>,
}

/// Scan the spool and return every authentic chunk. Read-only.
pub fn scan(path: &Path, key: &Key) -> Result<(RecoveryReport, Vec<TimedAudio>, u64)> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut hb = [0u8; HEADER_LEN];
    file.read_exact(&mut hb)
        .map_err(|_| DictateError::Storage("spool header missing".into()))?;
    let header = SpoolHeader::parse(&hb)?;
    if header.key_id != key.id() {
        return Err(DictateError::Crypto(
            "spool was written with a different key".into(),
        ));
    }
    let mut opener = StreamOpener::new(key, header.nonce_prefix);
    let mut chunks = Vec::new();
    let mut audio = Vec::new();
    let mut quarantined = Vec::new();
    let mut offset = HEADER_LEN as u64;
    let mut valid_end = offset;
    let mut finished = false;
    let mut next_seq = 0u64;
    let mut end_frame = 0u64;
    let ch = u64::from(header.channels);

    while offset + CHUNK_HEADER_LEN as u64 <= file_len && !finished {
        let mut ch_hdr = [0u8; CHUNK_HEADER_LEN];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut ch_hdr)?;
        let len = u32::from_le_bytes([ch_hdr[0], ch_hdr[1], ch_hdr[2], ch_hdr[3]]);
        let mut seqb = [0u8; 8];
        seqb.copy_from_slice(&ch_hdr[4..12]);
        let seq = u64::from_le_bytes(seqb);
        let mut tb = [0u8; 8];
        tb.copy_from_slice(&ch_hdr[12..20]);
        let t_start = u64::from_le_bytes(tb);
        let body_end = offset + CHUNK_HEADER_LEN as u64 + u64::from(len);
        if len == 0 || len > MAX_CHUNK_BYTES || body_end > file_len || seq != next_seq {
            break; // torn or garbage tail
        }
        let mut body = vec![0u8; len as usize];
        file.read_exact(&mut body)?;
        let aad = chunk_aad(&header.session_id, seq, t_start);
        match opener.open(&body, &aad) {
            Ok(opened) => {
                let samples = flac::decode(&opened.plaintext)?;
                end_frame = t_start + samples.len() as u64 / ch;
                chunks.push(ChunkInfo {
                    seq,
                    t_start_frames: t_start,
                    offset,
                    len,
                });
                if !samples.is_empty() {
                    audio.push(TimedAudio {
                        t_start_frames: t_start,
                        interleaved: samples,
                    });
                }
                finished = opened.last;
                valid_end = body_end;
            }
            Err(_) if body_end < file_len => {
                // Damaged chunk in the middle: quarantine and continue.
                tracing::warn!(seq, "spool chunk failed authentication; quarantined");
                quarantined.push(seq);
                opener.skip();
                valid_end = body_end;
            }
            Err(_) => break, // torn final chunk
        }
        next_seq = seq + 1;
        offset = body_end;
    }

    let report = RecoveryReport {
        header,
        chunks,
        quarantined,
        truncated_bytes: file_len - valid_end,
        finished,
        next_seq,
        next_counter: u32::try_from(next_seq).unwrap_or(u32::MAX),
        end_frame,
    };
    Ok((report, audio, valid_end))
}

/// Scan and truncate any torn tail so the file can be appended to again.
pub fn recover(path: &Path, key: &Key) -> Result<RecoveryReport> {
    let (report, _, valid_end) = scan(path, key)?;
    if report.truncated_bytes > 0 {
        tracing::warn!(bytes = report.truncated_bytes, "truncating torn spool tail");
        let f = OpenOptions::new().write(true).open(path)?;
        f.set_len(valid_end)?;
        f.sync_all()?;
    }
    Ok(report)
}

/// Read the whole spool and render it as continuous per-channel audio, with
/// silence inserted for gaps (pauses, quarantined chunks).
pub fn read_timeline(path: &Path, key: &Key) -> Result<(SpoolHeader, Vec<Vec<i16>>)> {
    let (report, audio, _) = scan(path, key)?;
    let ch = usize::from(report.header.channels);
    let total = report.end_frame as usize;
    let mut out = vec![vec![0i16; total]; ch];
    for piece in audio {
        let start = piece.t_start_frames as usize;
        for (i, frame) in piece.interleaved.chunks_exact(ch).enumerate() {
            for (c, &s) in frame.iter().enumerate() {
                if let Some(slot) = out[c].get_mut(start + i) {
                    *slot = s;
                }
            }
        }
    }
    Ok((report.header, out))
}

/// Disk-space guard (SPEC §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskAction {
    Ok,
    Warn,
    /// Switch the spool to a lossy codec to stretch remaining space.
    Economize,
    /// Stop cleanly and finalise.
    Stop,
}

pub fn disk_action(free_bytes: u64) -> DiskAction {
    const MB: u64 = 1024 * 1024;
    match free_bytes {
        f if f < 50 * MB => DiskAction::Stop,
        f if f < 300 * MB => DiskAction::Economize,
        f if f < 2048 * MB => DiskAction::Warn,
        _ => DiskAction::Ok,
    }
}

pub fn free_space(dir: &Path) -> Result<u64> {
    fs2::available_space(dir).map_err(DictateError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize, ch: usize) -> Vec<i16> {
        (0..frames * ch)
            .map(|i| ((i as f32 * 0.01).sin() * 6000.0) as i16)
            .collect()
    }

    fn setup() -> Result<(tempfile::TempDir, PathBuf, Key)> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("s.spool");
        Ok((dir, p, Key::generate()))
    }

    #[test]
    fn clean_roundtrip_two_channels() -> Result<()> {
        let (_d, p, k) = setup()?;
        let x = sine(40_000, 2);
        let mut w = SpoolWriter::create(&p, &k, [1; 16], 2, 16_000, SyncPolicy::Never)?;
        w.write(&x[..10_000])?;
        w.write(&x[10_000..])?;
        w.finish()?;
        let rep = recover(&p, &k)?;
        assert!(rep.finished && rep.quarantined.is_empty() && rep.truncated_bytes == 0);
        let (_, chans) = read_timeline(&p, &k)?;
        assert_eq!(crate::dsp::interleave(&chans), x);
        Ok(())
    }

    #[test]
    fn crash_mid_chunk_loses_at_most_the_tail() -> Result<()> {
        let (_d, p, k) = setup()?;
        let x = sine(16_000 * 5 + 500, 1);
        let mut w = SpoolWriter::create(&p, &k, [2; 16], 1, 16_000, SyncPolicy::Never)?;
        w.write(&x)?;
        drop(w); // simulated crash: no finish(), 500 frames still buffered
                 // Simulate a torn write of a 6th chunk.
        let mut f = OpenOptions::new().append(true).open(&p)?;
        f.write_all(&[200, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3])?;
        drop(f);
        let rep = recover(&p, &k)?;
        assert!(!rep.finished);
        assert_eq!(rep.chunks.len(), 5);
        assert!(rep.truncated_bytes > 0);
        let (_, chans) = read_timeline(&p, &k)?;
        assert_eq!(chans[0], x[..80_000]);
        // Resume appending after recovery.
        let mut w = SpoolWriter::resume(&p, &k, SyncPolicy::Never)?;
        w.write(&x[..16_000])?;
        w.finish()?;
        let (_, chans) = read_timeline(&p, &k)?;
        assert_eq!(chans[0].len(), 96_000);
        Ok(())
    }

    #[test]
    fn damaged_middle_chunk_is_quarantined_and_rest_kept() -> Result<()> {
        let (_d, p, k) = setup()?;
        let x = sine(16_000 * 3, 1);
        let mut w = SpoolWriter::create(&p, &k, [3; 16], 1, 16_000, SyncPolicy::Never)?;
        w.write(&x)?;
        w.finish()?;
        let (rep, _, _) = scan(&p, &k)?;
        let target = &rep.chunks[1];
        let mut bytes = std::fs::read(&p)?;
        let flip = (target.offset as usize) + CHUNK_HEADER_LEN + 10;
        bytes[flip] ^= 0xFF;
        std::fs::write(&p, &bytes)?;
        let (rep, audio, _) = scan(&p, &k)?;
        assert_eq!(rep.quarantined, vec![1]);
        assert!(rep.finished);
        assert_eq!(audio.len(), 2);
        let (_, chans) = read_timeline(&p, &k)?;
        assert_eq!(chans[0][..16_000], x[..16_000]);
        assert!(chans[0][16_000..32_000].iter().all(|&s| s == 0));
        assert_eq!(chans[0][32_000..], x[32_000..]);
        Ok(())
    }

    #[test]
    fn wrong_key_is_rejected() -> Result<()> {
        let (_d, p, k) = setup()?;
        let w = SpoolWriter::create(&p, &k, [4; 16], 1, 16_000, SyncPolicy::Never)?;
        w.finish()?;
        assert!(matches!(
            scan(&p, &Key::generate()),
            Err(DictateError::Crypto(_))
        ));
        Ok(())
    }

    #[test]
    fn gaps_become_silence() -> Result<()> {
        let (_d, p, k) = setup()?;
        let mut w = SpoolWriter::create(&p, &k, [5; 16], 1, 16_000, SyncPolicy::Never)?;
        w.write(&vec![100; 8_000])?;
        w.skip_frames(4_000)?;
        w.write(&vec![200; 8_000])?;
        w.finish()?;
        let (_, chans) = read_timeline(&p, &k)?;
        assert_eq!(chans[0].len(), 20_000);
        assert_eq!(chans[0][9_000], 0);
        assert_eq!(chans[0][19_999], 200);
        Ok(())
    }

    #[test]
    fn disk_thresholds() {
        assert_eq!(disk_action(10 * 1024 * 1024), DiskAction::Stop);
        assert_eq!(disk_action(100 * 1024 * 1024), DiskAction::Economize);
        assert_eq!(disk_action(1024 * 1024 * 1024), DiskAction::Warn);
        assert_eq!(disk_action(u64::MAX), DiskAction::Ok);
    }
}

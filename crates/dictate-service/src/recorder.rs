//! Device-agnostic recording sink (SPEC §4.1–4.3).
//!
//! Each source (microphone, system audio) is pushed separately as mono f32
//! at its device rate. Per channel: 80 Hz high-pass → resample to 16 kHz.
//! Channels are interleaved (mic = channel 0, system = channel 1) and written
//! to the encrypted, crash-safe spool. A mono mix is fanned out to live
//! captions without ever blocking: if the caption thread falls behind,
//! audio is dropped from captions only (the spool never drops).

use crate::live::LiveMsg;
use crate::service::Service;
use dictate_audio::dsp::{self, HighPass, Level};
use dictate_audio::resample::StreamResampler;
use dictate_audio::spool::{self, DiskAction, SpoolWriter, SyncPolicy};
use dictate_core::{DictateError, Result, SessionId, SessionSource, Transition};
use serde::Serialize;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::Duration;

pub const RATE: u32 = 16_000;
const DISK_CHECK_FRAMES: u64 = RATE as u64 * 5;

struct Channel {
    hp: HighPass,
    rs: StreamResampler,
    /// Resampled audio not yet written (waiting for the other channel).
    buf: Vec<f32>,
    level: Level,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecorderStatus {
    pub session_id: SessionId,
    pub elapsed_ms: u64,
    pub levels_dbfs: Vec<f32>,
    pub clipped: bool,
    pub paused: bool,
    pub disk: &'static str,
    pub captions_dropped_ms: u64,
}

pub struct Recorder {
    pub id: SessionId,
    writer: SpoolWriter,
    chans: Vec<Channel>,
    paused: bool,
    live: Option<SyncSender<LiveMsg>>,
    live_gap_ms: u64,
    captions_dropped_ms: u64,
    since_disk_check: u64,
    disk: DiskAction,
}

impl Recorder {
    /// Create a session and start recording. `input_rates` has one entry per
    /// source (1 = mic or system only, 2 = mic + system).
    pub fn start(
        svc: &Service,
        workspace_id: &str,
        title: &str,
        source: SessionSource,
        input_rates: &[u32],
    ) -> Result<Self> {
        if input_rates.is_empty() || input_rates.len() > 2 {
            return Err(DictateError::Device("record one or two sources".into()));
        }
        let free = spool::free_space(&svc.paths.audio_dir())?;
        if spool::disk_action(free) == DiskAction::Stop {
            return Err(DictateError::DiskFull);
        }
        let mut store = svc.store()?;
        let row = store.create_session(workspace_id, title, source)?;
        let key = store.session_key(row.id)?;
        let writer = SpoolWriter::create(
            &svc.paths.spool(row.id),
            &key,
            *row.id.0.as_bytes(),
            input_rates.len() as u8,
            RATE,
            SyncPolicy::EveryChunk,
        )?;
        // Journal "recording" only once the spool exists.
        store.transition(
            row.id,
            Transition::Start,
            serde_json::json!({ "channels": input_rates.len() }),
        )?;
        store.audit("user", "session.record", &row.id.to_string())?;
        let chans = input_rates
            .iter()
            .map(|&r| {
                Ok(Channel {
                    hp: HighPass::new(80.0, r as f32),
                    rs: StreamResampler::new(r, RATE)?,
                    buf: Vec::new(),
                    level: Level::default(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            id: row.id,
            writer,
            chans,
            paused: false,
            live: None,
            live_gap_ms: 0,
            captions_dropped_ms: 0,
            since_disk_check: 0,
            disk: spool::disk_action(free),
        })
    }

    pub fn set_live(&mut self, tx: SyncSender<LiveMsg>) {
        self.live = Some(tx);
    }

    pub fn channels(&self) -> usize {
        self.chans.len()
    }

    /// Push mono samples for one source at its device rate.
    pub fn push(&mut self, channel: usize, mono: &[f32]) -> Result<()> {
        if self.paused {
            return Ok(());
        }
        let ch = self
            .chans
            .get_mut(channel)
            .ok_or_else(|| DictateError::Device(format!("no channel {channel}")))?;
        let mut x = mono.to_vec();
        ch.hp.process(&mut x);
        ch.level = dsp::level(&x);
        let y = ch.rs.push(&x)?;
        ch.buf.extend(y);
        self.pump()
    }

    /// Write every frame available on all channels.
    fn pump(&mut self) -> Result<()> {
        let n = self.chans.iter().map(|c| c.buf.len()).min().unwrap_or(0);
        if n == 0 {
            return Ok(());
        }
        let cols: Vec<Vec<f32>> = self
            .chans
            .iter_mut()
            .map(|c| c.buf.drain(..n).collect())
            .collect();
        let inter = dsp::interleave(&cols);
        self.writer.write(&dsp::f32_to_i16(&inter))?;
        self.fan_out(&cols, n);
        self.since_disk_check += n as u64;
        if self.since_disk_check >= DISK_CHECK_FRAMES {
            self.since_disk_check = 0;
            let dir = self
                .writer
                .path()
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_default();
            self.disk = spool::disk_action(spool::free_space(&dir)?);
        }
        Ok(())
    }

    fn fan_out(&mut self, cols: &[Vec<f32>], n: usize) {
        let Some(tx) = &self.live else { return };
        let k = cols.len() as f32;
        let mix: Vec<f32> = (0..n)
            .map(|i| cols.iter().map(|c| c[i]).sum::<f32>() / k)
            .collect();
        let ms = n as u64 * 1000 / u64::from(RATE);
        match tx.try_send(LiveMsg {
            gap_ms: self.live_gap_ms,
            pcm: mix,
            flush: false,
        }) {
            Ok(()) => self.live_gap_ms = 0,
            Err(TrySendError::Full(_)) => {
                self.live_gap_ms += ms;
                self.captions_dropped_ms += ms;
            }
            Err(TrySendError::Disconnected(_)) => self.live = None,
        }
    }

    pub fn status(&self) -> RecorderStatus {
        RecorderStatus {
            session_id: self.id,
            elapsed_ms: self.writer.position_frames() * 1000 / u64::from(RATE),
            levels_dbfs: self.chans.iter().map(|c| c.level.rms_dbfs).collect(),
            clipped: self.chans.iter().any(|c| c.level.clipped),
            paused: self.paused,
            disk: match self.disk {
                DiskAction::Ok => "ok",
                DiskAction::Warn => "low",
                DiskAction::Economize => "very_low",
                DiskAction::Stop => "full",
            },
            captions_dropped_ms: self.captions_dropped_ms,
        }
    }

    /// The disk guard wants the recording stopped.
    pub fn must_stop(&self) -> bool {
        self.disk == DiskAction::Stop
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.writer.position_frames() * 1000 / u64::from(RATE)
    }

    pub fn pause(&mut self, svc: &Service) -> Result<()> {
        if self.paused {
            return Ok(());
        }
        self.writer.flush()?;
        for c in &mut self.chans {
            c.buf.clear();
        }
        // End the live caption in progress at the pause.
        if let Some(tx) = &self.live {
            let _ = tx.try_send(LiveMsg {
                gap_ms: 0,
                pcm: Vec::new(),
                flush: true,
            });
        }
        svc.store()?.transition(
            self.id,
            Transition::Pause,
            serde_json::json!({ "at_ms": self.elapsed_ms() }),
        )?;
        self.paused = true;
        Ok(())
    }

    pub fn resume(&mut self, svc: &Service) -> Result<()> {
        if !self.paused {
            return Ok(());
        }
        svc.store()?.transition(
            self.id,
            Transition::Resume,
            serde_json::json!({ "at_ms": self.elapsed_ms() }),
        )?;
        self.paused = false;
        Ok(())
    }

    pub fn mark(&self, svc: &Service, label: &str) -> Result<u64> {
        let at = self.elapsed_ms();
        svc.store()?.add_marker(self.id, at, label)?;
        Ok(at)
    }

    /// Stop cleanly: drain resampler tails, close the spool, journal Stop.
    /// The session is then in Finalizing and should be queued.
    pub fn stop(mut self, svc: &Service) -> Result<SessionId> {
        if !self.paused {
            for c in &mut self.chans {
                let tail = c.rs.finish()?;
                c.buf.extend(tail);
            }
            // Pad shorter channels so no tail audio is lost.
            let max = self.chans.iter().map(|c| c.buf.len()).max().unwrap_or(0);
            for c in &mut self.chans {
                c.buf.resize(max, 0.0);
            }
            self.pump()?;
        }
        self.live = None;
        let elapsed = self.elapsed_ms();
        self.writer.finish()?;
        let mut store = svc.store()?;
        store.transition(
            self.id,
            Transition::Stop,
            serde_json::json!({ "at_ms": elapsed }),
        )?;
        store.update_session_meta(self.id, None, None, Some(elapsed as i64))?;
        Ok(self.id)
    }
}

/// Poll interval for the capture loop.
pub const TICK: Duration = Duration::from_millis(50);

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_core::SessionState;
    use dictate_crypto::Key;
    use dictate_worker::paths::AppPaths;

    fn tone(rate: u32, secs: f32, f: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .map(|i| (i as f32 * f * std::f32::consts::TAU / rate as f32).sin() * 0.3)
            .collect()
    }

    #[test]
    fn two_channel_recording_round_trips_through_spool() -> Result<()> {
        let d = tempfile::tempdir()?;
        let paths = AppPaths::new(d.path());
        let svc = Service::open(paths.clone(), Key::generate())?;
        let ws = svc.store()?.ensure_default_workspace()?;
        let mut rec = Recorder::start(
            &svc,
            &ws.id,
            "Standup",
            SessionSource::Both,
            &[48_000, 44_100],
        )?;
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        rec.set_live(tx);
        let mic = tone(48_000, 3.0, 440.0);
        let sys = tone(44_100, 3.0, 660.0);
        for (a, b) in mic.chunks(4800).zip(sys.chunks(4410)) {
            rec.push(0, a)?;
            rec.push(1, b)?;
        }
        rec.pause(&svc)?;
        rec.push(0, &mic[..4800])?; // ignored while paused
        rec.resume(&svc)?;
        assert_eq!(rec.mark(&svc, "action item")? / 100, rec.elapsed_ms() / 100);
        let st = rec.status();
        assert_eq!(st.levels_dbfs.len(), 2);
        assert!(st.levels_dbfs[0] > -20.0);
        assert!(st.captions_dropped_ms > 0, "bounded channel overflowed");
        let id = rec.stop(&svc)?;
        drop(rx);

        let row = svc.store()?.session(id)?;
        assert_eq!(row.state, SessionState::Finalizing);
        assert!(
            (2_900..=3_100).contains(&row.duration_ms),
            "{}",
            row.duration_ms
        );
        let key = svc.store()?.session_key(id)?;
        let (hdr, chans) = spool::read_timeline(&paths.spool(id), &key)?;
        assert_eq!(hdr.channels, 2);
        assert_eq!(chans[0].len(), chans[1].len());
        assert!(
            (47_000..=49_000).contains(&chans[0].len()),
            "{}",
            chans[0].len()
        );
        Ok(())
    }
}

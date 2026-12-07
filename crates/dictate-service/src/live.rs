//! Live caption thread (SPEC §5.1 live path).
//!
//! The engine is built *on* the thread (ONNX sessions are not moved between
//! threads). Captions are delivered through a callback; final captions are
//! also collected so the app can save a provisional "live" transcript the
//! moment recording stops, before the final pass finishes.

use dictate_asr::live::{Caption, LiveConfig, LiveTranscriber};
use dictate_asr::{AsrEngine, DecodeOptions};
use dictate_core::transcript::{Segment, TranscriptDoc, Word};
use dictate_core::Result;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::thread::JoinHandle;

/// Audio for the caption thread. `gap_ms` is audio dropped just before this
/// block because the thread was behind.
pub struct LiveMsg {
    pub gap_ms: u64,
    pub pcm: Vec<f32>,
    /// Finish the utterance in progress before this block (recording was
    /// paused), so words from before and after a pause are not joined.
    pub flush: bool,
}

pub struct LiveCaptions {
    tx: Option<SyncSender<LiveMsg>>,
    handle: Option<JoinHandle<Vec<Vec<Word>>>>,
}

/// ~3 s of 16 kHz audio in 100 ms blocks.
const QUEUE: usize = 30;

impl LiveCaptions {
    pub fn spawn<F, C>(factory: F, opts: DecodeOptions, mut on_caption: C) -> Self
    where
        F: FnOnce() -> Result<Box<dyn AsrEngine>> + Send + 'static,
        C: FnMut(Caption) + Send + 'static,
    {
        let (tx, rx) = sync_channel::<LiveMsg>(QUEUE);
        let handle = std::thread::Builder::new()
            .name("live-captions".into())
            .spawn(move || run(factory, opts, rx, &mut on_caption))
            .ok();
        Self {
            tx: Some(tx),
            handle,
        }
    }

    pub fn sender(&self) -> Option<SyncSender<LiveMsg>> {
        self.tx.clone()
    }

    /// Close the queue, let the thread flush, and return the final
    /// utterances as a provisional transcript.
    pub fn finish(mut self, model_id: &str) -> TranscriptDoc {
        self.tx = None;
        let utts = self
            .handle
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let segments = utts
            .into_iter()
            .filter(|w| !w.is_empty())
            .enumerate()
            .map(|(i, words)| Segment {
                id: i as u32,
                speaker: None,
                start_ms: words.first().map_or(0, |w| w.start_ms),
                end_ms: words.last().map_or(0, |w| w.end_ms),
                words,
            })
            .collect();
        TranscriptDoc {
            language: None,
            model_ids: vec![model_id.to_string()],
            segments,
            gaps: Vec::new(),
        }
    }
}

fn run<F, C>(
    factory: F,
    opts: DecodeOptions,
    rx: Receiver<LiveMsg>,
    on_caption: &mut C,
) -> Vec<Vec<Word>>
where
    F: FnOnce() -> Result<Box<dyn AsrEngine>>,
    C: FnMut(Caption),
{
    let mut finals = Vec::new();
    let mut engine = match factory() {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(code = %e.code(), "live captions unavailable");
            while rx.recv().is_ok() {}
            return finals;
        }
    };
    let mut lt = LiveTranscriber::new(LiveConfig::default(), opts);
    let mut emit = |caps: Vec<Caption>, finals: &mut Vec<Vec<Word>>| {
        for c in caps {
            if let Caption::Final { words } = &c {
                finals.push(words.clone());
            }
            on_caption(c);
        }
    };
    while let Ok(msg) = rx.recv() {
        if msg.flush {
            match lt.flush(engine.as_mut()) {
                Ok(c) => emit(c, &mut finals),
                Err(e) => tracing::warn!(code = %e.code(), "live caption decode failed"),
            }
        }
        if msg.gap_ms > 0 {
            lt.skip_ms(msg.gap_ms);
        }
        match lt.push(engine.as_mut(), &msg.pcm) {
            Ok(c) => emit(c, &mut finals),
            Err(e) => tracing::warn!(code = %e.code(), "live caption decode failed"),
        }
    }
    if let Ok(c) = lt.flush(engine.as_mut()) {
        emit(c, &mut finals);
    }
    finals
}

#[cfg(test)]
mod tests {
    use super::*;
    use dictate_asr::mock::ScriptedEngine;
    use std::sync::{Arc, Mutex};

    #[test]
    fn captions_flow_and_provisional_transcript() -> Result<()> {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        let live = LiveCaptions::spawn(
            || Ok(Box::new(ScriptedEngine::words_per_second(2.0)) as Box<dyn AsrEngine>),
            DecodeOptions::default(),
            move |c| {
                if let Ok(mut v) = g.lock() {
                    v.push(c);
                }
            },
        );
        let tx = live
            .sender()
            .ok_or_else(|| dictate_core::DictateError::Internal("tx".into()))?;
        // 2 s speech, 1 s silence, 2 s speech.
        for s in 0..5 {
            let loud = s != 2;
            for _ in 0..10 {
                let pcm: Vec<f32> = (0..1600)
                    .map(|i| {
                        if loud {
                            ((i as f32) * 0.07).sin() * 0.3
                        } else {
                            0.0001
                        }
                    })
                    .collect();
                tx.send(LiveMsg {
                    gap_ms: 0,
                    pcm,
                    flush: false,
                })
                .map_err(|_| dictate_core::DictateError::Internal("send".into()))?;
            }
        }
        drop(tx);
        let doc = live.finish("scripted");
        assert!(doc.segments.len() >= 2, "{:?}", doc.segments.len());
        let caps = got.lock().map(|v| v.len()).unwrap_or(0);
        assert!(caps >= 2);
        Ok(())
    }

    #[test]
    fn a_pause_ends_the_caption_in_progress() -> dictate_core::Result<()> {
        let live = LiveCaptions::spawn(
            || Ok(Box::new(ScriptedEngine::words_per_second(3.0)) as Box<dyn AsrEngine>),
            DecodeOptions::default(),
            |_| {},
        );
        let tx = live
            .sender()
            .ok_or_else(|| dictate_core::DictateError::Internal("tx".into()))?;
        let speech =
            |_: usize| -> Vec<f32> { (0..1600).map(|i| ((i as f32) * 0.07).sin() * 0.3).collect() };
        // 2 s of speech, pause, 2 s of speech: no silence in between.
        for k in 0..40 {
            tx.send(LiveMsg {
                gap_ms: 0,
                pcm: speech(k),
                flush: k == 20,
            })
            .map_err(|_| dictate_core::DictateError::Internal("send".into()))?;
        }
        drop(tx);
        let doc = live.finish("scripted");
        assert_eq!(doc.segments.len(), 2, "{:?}", doc.segments);
        Ok(())
    }
}

//! Live device capture via cpal (SPEC §4.1–4.2).
//!
//! The audio callback does no allocation, locking or I/O: it copies samples
//! into a lock-free SPSC ring buffer. A consumer thread (owned by the app)
//! drains the ring into the spool and fans out to the live pipeline.
//!
//! System-audio capture: on Windows, opening an *output* device as an input
//! stream gives WASAPI loopback. On Linux, PipeWire/PulseAudio "monitor"
//! sources appear as input devices. On macOS, system audio requires
//! ScreenCaptureKit, which is implemented in the app shell (not here).

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use dictate_core::{DictateError, Result};
use rtrb::{Consumer, RingBuffer};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    pub name: String,
    pub is_default: bool,
    /// Output device usable as loopback (Windows) or a monitor source (Linux).
    pub is_loopback: bool,
}

pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default_in = host.default_input_device().and_then(|d| d.name().ok());
    let mut out = Vec::new();
    for d in host
        .input_devices()
        .map_err(|e| DictateError::Device(e.to_string()))?
    {
        let name = d.name().unwrap_or_else(|_| "Unknown".into());
        let is_loopback = name.to_lowercase().contains("monitor");
        out.push(DeviceInfo {
            is_default: Some(&name) == default_in.as_ref(),
            name,
            is_loopback,
        });
    }
    if cfg!(target_os = "windows") {
        for d in host
            .output_devices()
            .map_err(|e| DictateError::Device(e.to_string()))?
        {
            let name = d.name().unwrap_or_else(|_| "Unknown".into());
            out.push(DeviceInfo {
                name: format!("{name} (system audio)"),
                is_default: false,
                is_loopback: true,
            });
        }
    }
    Ok(out)
}

/// A running capture. Dropping it stops the stream.
pub struct Capture {
    _stream: cpal::Stream,
    pub consumer: Consumer<f32>,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Open a device by name (or the default input when `None`).
pub fn open(name: Option<&str>) -> Result<Capture> {
    let host = cpal::default_host();
    let dev_err = |e: &dyn std::fmt::Display| DictateError::Device(e.to_string());
    let device = match name {
        None => host
            .default_input_device()
            .ok_or_else(|| DictateError::Device("no input device".into()))?,
        Some(n) => {
            let base = n.trim_end_matches(" (system audio)");
            let mut found = host
                .input_devices()
                .map_err(|e| dev_err(&e))?
                .find(|d| d.name().map(|x| x == n).unwrap_or(false));
            if found.is_none() && cfg!(target_os = "windows") {
                found = host
                    .output_devices()
                    .map_err(|e| dev_err(&e))?
                    .find(|d| d.name().map(|x| x == base).unwrap_or(false));
            }
            found.ok_or_else(|| DictateError::Device(format!("device not found: {n}")))?
        }
    };
    let config = device
        .default_input_config()
        .or_else(|_| device.default_output_config())
        .map_err(|e| dev_err(&e))?;
    let sample_rate = config.sample_rate().0;
    let channels = config.channels();
    // ≥ 10 s of headroom (SPEC §4.2).
    let (mut producer, consumer) =
        RingBuffer::<f32>::new(sample_rate as usize * usize::from(channels) * 10);
    let err_fn = |e: cpal::StreamError| tracing::error!(error = %e, "capture stream error");
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &config.into(),
            move |data: &[f32], _| {
                for &s in data {
                    let _ = producer.push(s);
                }
            },
            err_fn,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream(
            &config.into(),
            move |data: &[i16], _| {
                for &s in data {
                    let _ = producer.push(f32::from(s) / 32768.0);
                }
            },
            err_fn,
            None,
        ),
        other => {
            return Err(DictateError::Device(format!(
                "unsupported sample format {other:?}"
            )))
        }
    }
    .map_err(|e| dev_err(&e))?;
    stream.play().map_err(|e| dev_err(&e))?;
    Ok(Capture {
        _stream: stream,
        consumer,
        sample_rate,
        channels,
    })
}

impl Capture {
    /// Drain everything currently buffered (interleaved f32).
    pub fn drain(&mut self, out: &mut Vec<f32>) {
        let n = self.consumer.slots();
        if let Ok(chunk) = self.consumer.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            chunk.commit_all();
        }
    }
}

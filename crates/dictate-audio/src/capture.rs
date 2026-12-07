//! Live device capture via cpal (SPEC §4.1–4.2).
//!
//! The audio callback does no allocation, locking or I/O: it copies samples
//! into a lock-free SPSC ring buffer. A consumer thread (owned by the app)
//! drains the ring into the spool and fans out to the live pipeline.
//!
//! System-audio capture: on Windows and macOS, opening an *output* device as
//! an input stream records what it plays (WASAPI loopback; on macOS 14.6+ a
//! Core Audio process tap on a private aggregate device, which asks for the
//! "System Audio Recording" permission). On Linux, PipeWire/PulseAudio
//! "monitor" sources appear as input devices.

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

fn dev_name(d: &cpal::Device) -> String {
    d.description()
        .map(|x| x.name().to_string())
        .unwrap_or_else(|_| "Unknown".into())
}

/// Output devices can be recorded as system audio on this platform: Windows,
/// or macOS 14.6+ (Core Audio process taps).
fn output_loopback() -> bool {
    if cfg!(target_os = "windows") {
        return true;
    }
    if !cfg!(target_os = "macos") {
        return false;
    }
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        std::process::Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .is_some_and(|v| macos_at_least(v.trim(), (14, 6)))
    })
}

/// "14.6.1" >= (14, 6)?
fn macos_at_least(version: &str, min: (u32, u32)) -> bool {
    let mut it = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let major = it.next().unwrap_or(0);
    let minor = it.next().unwrap_or(0);
    (major, minor) >= min
}

/// The suffix that marks an output device opened for loopback.
const SYSTEM_SUFFIX: &str = " (system audio)";

/// System-audio name for an output device name.
pub fn system_audio_name(output_name: &str) -> String {
    format!("{output_name}{SYSTEM_SUFFIX}")
}

pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default_in = host.default_input_device().map(|d| dev_name(&d));
    let mut out = Vec::new();
    for d in host
        .input_devices()
        .map_err(|e| DictateError::Device(e.to_string()))?
    {
        let name = dev_name(&d);
        let is_loopback = name.to_lowercase().contains("monitor");
        out.push(DeviceInfo {
            is_default: Some(&name) == default_in.as_ref(),
            name,
            is_loopback,
        });
    }
    if output_loopback() {
        for d in host
            .output_devices()
            .map_err(|e| DictateError::Device(e.to_string()))?
        {
            out.push(DeviceInfo {
                name: system_audio_name(&dev_name(&d)),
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
            let mut found = host
                .input_devices()
                .map_err(|e| dev_err(&e))?
                .find(|d| dev_name(d) == n);
            if let (None, Some(base), true) =
                (&found, n.strip_suffix(SYSTEM_SUFFIX), output_loopback())
            {
                found = host
                    .output_devices()
                    .map_err(|e| dev_err(&e))?
                    .find(|d| dev_name(d) == base);
            }
            found.ok_or_else(|| DictateError::Device(format!("device not found: {n}")))?
        }
    };
    let config = device
        .default_input_config()
        .or_else(|_| device.default_output_config())
        .map_err(|e| dev_err(&e))?;
    let sample_rate = config.sample_rate();
    let channels = config.channels();
    // ≥ 10 s of headroom (SPEC §4.2).
    let (mut producer, consumer) =
        RingBuffer::<f32>::new(sample_rate as usize * usize::from(channels) * 10);
    let err_fn = |e: cpal::Error| tracing::error!(error = %e, "capture stream error");
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            config.into(),
            move |data: &[f32], _| {
                for &s in data {
                    let _ = producer.push(s);
                }
            },
            err_fn,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream(
            config.into(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_versions() {
        assert!(macos_at_least("14.6", (14, 6)));
        assert!(macos_at_least("15.0.1", (14, 6)));
        assert!(macos_at_least("26.1", (14, 6)));
        assert!(!macos_at_least("14.5.2", (14, 6)));
        assert!(!macos_at_least("13.7", (14, 6)));
        assert!(!macos_at_least("", (14, 6)));
    }

    #[test]
    fn system_audio_names_round_trip() {
        let n = system_audio_name("Speakers");
        assert_eq!(n.strip_suffix(SYSTEM_SUFFIX), Some("Speakers"));
    }
}

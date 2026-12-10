//! Out-of-process LLM (SPEC §3.1 crash isolation).
//!
//! llama.cpp runs in its own sidecar (`dictate-llm-host`) rather than inside
//! the worker. Besides isolating crashes and memory, this is required on
//! Linux: the prebuilt ONNX Runtime used by sherpa-onnx and a locally built
//! llama.cpp instantiate libstdc++ templates (e.g. `std::regex`) from
//! different toolchains, and linking both into one binary corrupts the heap.
//!
//! Wire format: u32 little-endian length + JSON, over the host's stdio.

use crate::{GenOptions, LlmEngine};
use dictate_core::{DictateError, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const MAX_MSG: u32 = 16 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostRequest {
    Load {
        id: String,
        gguf: String,
        n_ctx: u32,
        threads: i32,
        gpu_layers: u32,
    },
    Generate {
        system: String,
        user: String,
        max_tokens: usize,
        temperature: f32,
        grammar: Option<String>,
    },
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostResponse {
    Loaded { context_tokens: usize },
    Text { text: String },
    Error { code: String, message: String },
}

pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> Result<()> {
    let body = serde_json::to_vec(msg).map_err(|e| DictateError::Internal(e.to_string()))?;
    let len = u32::try_from(body.len())
        .map_err(|_| DictateError::Internal("message too large".into()))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&body)?;
    w.flush()?;
    Ok(())
}

/// `Ok(None)` on clean EOF.
pub fn read_frame<R: Read, T: DeserializeOwned>(r: &mut R) -> Result<Option<T>> {
    let mut lb = [0u8; 4];
    match r.read_exact(&mut lb) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(lb);
    if len > MAX_MSG {
        return Err(DictateError::Internal("IPC message too large".into()));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| DictateError::Internal(format!("IPC decode: {e}")))
}

fn host_err(code: &str, message: String) -> DictateError {
    match code {
        c if c.starts_with("E-MODEL") => DictateError::Model(message),
        _ => DictateError::Inference(message),
    }
}

/// Client side: an [`LlmEngine`] backed by a `dictate-llm-host` process.
pub struct SubprocessLlm {
    id: String,
    ctx: usize,
    child: Child,
    tx: BufWriter<ChildStdin>,
    rx: BufReader<ChildStdout>,
}

impl SubprocessLlm {
    pub fn spawn(
        host_exe: &Path,
        id: impl Into<String>,
        gguf: &Path,
        n_ctx: u32,
        threads: i32,
        gpu_layers: u32,
    ) -> Result<Self> {
        let id = id.into();
        let mut child = Command::new(host_exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| DictateError::Model(format!("cannot start LLM host: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DictateError::Internal("llm host stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DictateError::Internal("llm host stdout".into()))?;
        let mut tx = BufWriter::new(stdin);
        let mut rx = BufReader::new(stdout);
        write_frame(
            &mut tx,
            &HostRequest::Load {
                id: id.clone(),
                gguf: gguf.to_string_lossy().into_owned(),
                n_ctx,
                threads,
                gpu_layers,
            },
        )?;
        match read_frame::<_, HostResponse>(&mut rx)? {
            Some(HostResponse::Loaded { context_tokens }) => Ok(Self {
                id,
                ctx: context_tokens,
                child,
                tx,
                rx,
            }),
            Some(HostResponse::Error { code, message }) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(host_err(&code, message))
            }
            other => {
                let _ = child.kill();
                let _ = child.wait();
                Err(DictateError::Model(format!(
                    "LLM host did not load: {other:?}"
                )))
            }
        }
    }

    /// The host binary next to `worker_exe` (same directory, same suffix).
    pub fn host_beside(worker_exe: &Path) -> Option<PathBuf> {
        let p = worker_exe
            .parent()?
            .join(format!("dictate-llm-host{}", std::env::consts::EXE_SUFFIX));
        p.exists().then_some(p)
    }
}

impl LlmEngine for SubprocessLlm {
    fn id(&self) -> &str {
        &self.id
    }
    fn context_tokens(&self) -> usize {
        self.ctx
    }
    fn generate(&mut self, system: &str, user: &str, opts: &GenOptions) -> Result<String> {
        write_frame(
            &mut self.tx,
            &HostRequest::Generate {
                system: system.into(),
                user: user.into(),
                max_tokens: opts.max_tokens,
                temperature: opts.temperature,
                grammar: opts.grammar.clone(),
            },
        )?;
        match read_frame::<_, HostResponse>(&mut self.rx)? {
            Some(HostResponse::Text { text }) => Ok(text),
            Some(HostResponse::Error { code, message }) => Err(host_err(&code, message)),
            Some(HostResponse::Loaded { .. }) => {
                Err(DictateError::Inference("unexpected LLM host reply".into()))
            }
            None => Err(DictateError::Inference("LLM host exited".into())),
        }
    }
}

impl Drop for SubprocessLlm {
    fn drop(&mut self) {
        let _ = write_frame(&mut self.tx, &HostRequest::Shutdown);
        let _ = self.child.wait();
    }
}

/// Host side: serve requests on stdio with any [`LlmEngine`] loader.
pub fn serve<L>(mut load: L) -> Result<()>
where
    L: FnMut(&str, &Path, u32, i32, u32) -> Result<Box<dyn LlmEngine>>,
{
    watch_parent();
    let stdin = std::io::stdin();
    let mut rx = BufReader::new(stdin.lock());
    let mut tx = BufWriter::new(std::io::stdout());
    let mut engine: Option<Box<dyn LlmEngine>> = None;
    while let Some(req) = read_frame::<_, HostRequest>(&mut rx)? {
        let resp = match req {
            HostRequest::Shutdown => break,
            HostRequest::Load {
                id,
                gguf,
                n_ctx,
                threads,
                gpu_layers,
            } => match load(&id, Path::new(&gguf), n_ctx, threads, gpu_layers) {
                Ok(e) => {
                    let ctx = e.context_tokens();
                    engine = Some(e);
                    HostResponse::Loaded {
                        context_tokens: ctx,
                    }
                }
                Err(e) => HostResponse::Error {
                    code: e.code().to_string(),
                    message: e.to_string(),
                },
            },
            HostRequest::Generate {
                system,
                user,
                max_tokens,
                temperature,
                grammar,
            } => match engine.as_mut() {
                None => HostResponse::Error {
                    code: "E-MODEL-001".into(),
                    message: "no model loaded".into(),
                },
                Some(e) => match e.generate(
                    &system,
                    &user,
                    &GenOptions {
                        max_tokens,
                        temperature,
                        grammar,
                    },
                ) {
                    Ok(text) => HostResponse::Text { text },
                    Err(e) => HostResponse::Error {
                        code: e.code().to_string(),
                        message: e.to_string(),
                    },
                },
            },
        };
        write_frame(&mut tx, &resp)?;
    }
    Ok(())
}

/// Exit if the worker that started this host is killed (force quit, crash):
/// otherwise a long generation would run on with nobody to read it. A
/// closed pipe alone is only noticed after the current generation.
fn watch_parent() {
    #[cfg(unix)]
    {
        let parent = std::os::unix::process::parent_id();
        let _ = std::thread::Builder::new()
            .name("parent-watch".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                if std::os::unix::process::parent_id() != parent {
                    std::process::exit(0);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() -> Result<()> {
        let mut buf = Vec::new();
        write_frame(
            &mut buf,
            &HostRequest::Generate {
                system: "s".into(),
                user: "u".into(),
                max_tokens: 5,
                temperature: 0.1,
                grammar: None,
            },
        )?;
        let back: Option<HostRequest> = read_frame(&mut buf.as_slice())?;
        assert!(matches!(
            back,
            Some(HostRequest::Generate { max_tokens: 5, .. })
        ));
        let empty: Option<HostRequest> = read_frame(&mut [].as_slice())?;
        assert!(empty.is_none());
        Ok(())
    }
}

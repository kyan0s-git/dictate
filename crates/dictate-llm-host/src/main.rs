//! `dictate-llm-host`: serves `dictate_llm::host` requests on stdio. Spawned
//! by the worker; never touches the library or audio, only the GGUF file it
//! is told to load and the prompt text it is sent.

use dictate_core::{DictateError, Result};
use dictate_llm::LlmEngine;
use std::path::Path;

#[allow(unused_variables)]
fn load(
    id: &str,
    gguf: &Path,
    n_ctx: u32,
    threads: i32,
    gpu_layers: u32,
) -> Result<Box<dyn LlmEngine>> {
    #[cfg(feature = "llama")]
    {
        let e = dictate_llm::llama::LlamaEngine::load(
            id.to_string(),
            gguf,
            n_ctx,
            threads,
            gpu_layers,
        )?;
        Ok(Box::new(e))
    }
    #[cfg(not(feature = "llama"))]
    {
        Err(DictateError::Model(
            "this build of dictate-llm-host has no LLM backend".into(),
        ))
    }
}

fn main() {
    if let Err(e) = dictate_llm::host::serve(load) {
        let e: DictateError = e;
        eprintln!("dictate-llm-host: {} ({e})", e.code());
        std::process::exit(1);
    }
}

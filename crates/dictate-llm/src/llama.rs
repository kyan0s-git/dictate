//! Local LLM via llama.cpp (GGUF, Q4_K_M by default). Grammar-constrained
//! decoding guarantees parseable JSON from the map step.

use crate::{GenOptions, LlmEngine};
use dictate_core::{DictateError, Result};
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;
use std::num::NonZeroU32;
use std::path::Path;

const BATCH: usize = 512;

fn inf(e: impl std::fmt::Display) -> DictateError {
    DictateError::Inference(format!("llm: {e}"))
}

pub struct LlamaEngine {
    id: String,
    backend: LlamaBackend,
    model: LlamaModel,
    n_ctx: u32,
    threads: i32,
}

impl LlamaEngine {
    pub fn load(
        id: impl Into<String>,
        gguf: &Path,
        n_ctx: u32,
        threads: i32,
        gpu_layers: u32,
    ) -> Result<Self> {
        if !gguf.exists() {
            return Err(DictateError::Model(format!(
                "missing model file {}",
                gguf.display()
            )));
        }
        let backend = LlamaBackend::init().map_err(inf)?;
        let params = LlamaModelParams::default().with_n_gpu_layers(gpu_layers);
        let model = LlamaModel::load_from_file(&backend, gguf, &params)
            .map_err(|e| DictateError::Model(format!("llm load: {e}")))?;
        let n_ctx = n_ctx.min(model.n_ctx_train().max(2048));
        Ok(Self {
            id: id.into(),
            backend,
            model,
            n_ctx,
            threads,
        })
    }

    fn render(&self, system: &str, user: &str) -> Result<String> {
        let msgs = vec![
            LlamaChatMessage::new("system".into(), system.into()).map_err(inf)?,
            LlamaChatMessage::new("user".into(), user.into()).map_err(inf)?,
        ];
        match self.model.chat_template(None) {
            Ok(t) => self.model.apply_chat_template(&t, &msgs, true).map_err(inf),
            // Models without an embedded template: ChatML is the safest default.
            Err(_) => Ok(format!("<|im_start|>system\n{system}<|im_end|>\n<|im_start|>user\n{user}<|im_end|>\n<|im_start|>assistant\n")),
        }
    }
}

impl LlmEngine for LlamaEngine {
    fn id(&self) -> &str {
        &self.id
    }

    fn context_tokens(&self) -> usize {
        self.n_ctx as usize
    }

    fn generate(&mut self, system: &str, user: &str, opts: &GenOptions) -> Result<String> {
        let prompt = self.render(system, user)?;
        let vocab = self.model.vocab();
        let tokens = vocab.tokenize(prompt.as_bytes(), false, true);
        if tokens.len() + opts.max_tokens >= self.n_ctx as usize {
            return Err(DictateError::Inference(
                "prompt too long for context window".into(),
            ));
        }
        let cparams = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(self.n_ctx))
            .with_n_batch(BATCH as u32)
            .with_n_threads(self.threads)
            .with_n_threads_batch(self.threads);
        let mut ctx = self
            .model
            .new_context(&self.backend, cparams)
            .map_err(inf)?;
        let mut batch = LlamaBatch::new(BATCH, 1);

        // Prompt processing in batches; logits only for the very last token.
        let mut pos: i32 = 0;
        for chunk in tokens.chunks(BATCH) {
            batch.clear();
            for (i, t) in chunk.iter().enumerate() {
                let last = pos as usize + 1 == tokens.len();
                batch.add(*t, pos, &[0], last).map_err(inf)?;
                let _ = i;
                pos += 1;
            }
            ctx.decode(&mut batch).map_err(inf)?;
        }

        let mut chain = Vec::new();
        if let Some(g) = &opts.grammar {
            chain.push(LlamaSampler::grammar(&self.model, g, "root").map_err(inf)?);
        }
        if opts.temperature <= 0.0 {
            chain.push(LlamaSampler::greedy());
        } else {
            chain.push(LlamaSampler::temp(opts.temperature));
            chain.push(LlamaSampler::dist(1234));
        }
        let mut sampler = LlamaSampler::chain_simple(chain);

        let mut out_bytes: Vec<u8> = Vec::new();
        for _ in 0..opts.max_tokens {
            let tok = sampler.sample(&ctx, batch.n_tokens() - 1);
            if vocab.is_eog(tok) {
                break;
            }
            out_bytes.extend(vocab.token_to_piece(tok, false, None));
            batch.clear();
            batch.add(tok, pos, &[0], true).map_err(inf)?;
            pos += 1;
            ctx.decode(&mut batch).map_err(inf)?;
        }
        Ok(String::from_utf8_lossy(&out_bytes).into_owned())
    }
}

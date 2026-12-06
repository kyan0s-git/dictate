//! Notes generation (SPEC §6).
//!
//! Pipeline: chunk transcript → map (structured items with segment
//! citations, JSON-constrained) → reduce (merge + de-duplicate) → summary from
//! merged items only → grounding check (drop or flag unsupported items).
//! [`extractive`] is the no-LLM fallback for weak hardware or when the user
//! disables LLMs.

pub mod extractive;
pub mod grounding;
pub mod host;
pub mod notes;
pub mod prompts;
pub mod templates;
pub mod text;

#[cfg(feature = "llama")]
pub mod llama;

pub use notes::{generate_notes, NoteDoc, NoteItem, NoteSection};
pub use templates::Template;

use dictate_core::Result;

#[derive(Debug, Clone)]
pub struct GenOptions {
    pub max_tokens: usize,
    pub temperature: f32,
    /// GBNF grammar constraining the output (llama.cpp).
    pub grammar: Option<String>,
}

impl Default for GenOptions {
    fn default() -> Self {
        Self {
            max_tokens: 1024,
            temperature: 0.2,
            grammar: None,
        }
    }
}

pub trait LlmEngine: Send {
    fn id(&self) -> &str;
    /// Context window in tokens.
    fn context_tokens(&self) -> usize;
    fn generate(&mut self, system: &str, user: &str, opts: &GenOptions) -> Result<String>;
}

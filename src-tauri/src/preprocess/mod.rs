//! Optional per-chunk text preprocessing before synthesis.
//!
//! [`pipeline`] runs a preprocessor one chunk ahead of synthesis on its own
//! thread, so chunk N+1 is rewritten while chunk N is synthesized and chunk
//! N-1 plays. [`llm`] is the OpenAI-compatible chat completions preprocessor.

pub mod llm;
pub mod pipeline;

pub use llm::{LlmPreprocessor, DEFAULT_SYSTEM_PROMPT};
pub use pipeline::{spawn_preprocess_pipeline, PreparedChunk, TextPreprocessor};

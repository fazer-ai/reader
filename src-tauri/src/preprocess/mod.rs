//! Optional per-chunk text preprocessing before synthesis.
//!
//! [`pipeline`] runs a preprocessor one chunk ahead of synthesis on its own
//! thread, so chunk N+1 is rewritten while chunk N is synthesized and chunk
//! N-1 plays (and prepares chunks inline when there is no preprocessor).
//! [`llm`] is the OpenAI-compatible chat completions preprocessor, and
//! [`cancel`] the read's cancellation token that aborts a request in flight.
//! [`cache`] keeps validated rewrites on disk, so rereading the same text
//! does not call the LLM again.

pub mod cache;
pub mod cancel;
pub mod llm;
pub mod pipeline;

pub use cancel::CancelToken;
pub use llm::{LlmPreprocessor, DEFAULT_SYSTEM_PROMPT};
pub use pipeline::{ChunkSource, TextPreprocessor};

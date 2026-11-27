//! Chunk preprocessing pipeline.
//!
//! A dedicated thread walks the chunks in order, rewrites each one with the
//! preprocessor (if any), applies the deterministic text rules and hands the
//! result to the synthesis loop through a bounded channel. The bound keeps
//! the preprocessor just ahead of synthesis: it rewrites chunk N+1 while
//! chunk N is synthesized, without racing through the whole text.
//!
//! A chunk whose preprocessing fails, times out or returns something
//! unusable is synthesized from its original text; the read goes on.
//! Cancellation (stop, model switch) ends the whole pipeline: the thread
//! checks `is_active` before every chunk and stops when the receiver is gone.

use std::sync::mpsc;
use std::sync::Arc;
use std::time::Instant;

use crate::text_rules::apply_text_rules;

/// Rewrites one chunk of text for reading aloud.
pub trait TextPreprocessor: Send + Sync {
    fn preprocess(&self, text: &str) -> Result<String, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreprocessOutcome {
    /// No preprocessor configured: the original text was used.
    Disabled,
    Rewritten,
    /// The preprocessor failed; the original text was used.
    FellBack(String),
}

#[derive(Debug, Clone)]
pub struct PreparedChunk {
    pub index: usize,
    /// Text handed to the engine (preprocessed or original, after text rules).
    pub text: String,
    pub outcome: PreprocessOutcome,
    pub preprocess_ms: u64,
}

/// Chunks the preprocessor may finish ahead of the one being synthesized,
/// besides the one it is working on.
pub const PREPROCESS_LOOKAHEAD: usize = 1;

/// Validates a preprocessor's output for `original`. Rejects empty output and
/// output so much longer than the input that the model answered or
/// commented instead of rewriting.
pub fn accept_preprocessed(original: &str, candidate: &str) -> Result<String, String> {
    let without_reasoning = strip_reasoning(candidate);
    let text = strip_code_fence(without_reasoning.trim()).trim();
    if text.is_empty() {
        return Err("empty output".into());
    }
    // Spelling out numbers, currency and acronyms can triple a short chunk;
    // a chatty answer ("Claro! Aqui está...") blows far past that.
    let limit = original.chars().count() * 4 + 120;
    let len = text.chars().count();
    if len > limit {
        return Err(format!("output too long ({len} chars for {limit} allowed)"));
    }
    Ok(text.to_string())
}

/// Drops `<think>...</think>` blocks that reasoning models emit before the answer.
fn strip_reasoning(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</think>") {
            Some(end) => rest = &rest[start + end + "</think>".len()..],
            // Unclosed block: everything after it is reasoning.
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Unwraps output fenced as a code block (```text ... ```).
fn strip_code_fence(text: &str) -> &str {
    let Some(inner) = text.strip_prefix("```") else {
        return text;
    };
    let Some(inner) = inner.strip_suffix("```") else {
        return text;
    };
    // Skip an optional language tag on the opening line.
    match inner.find('\n') {
        Some(newline) if !inner[..newline].contains(' ') => &inner[newline + 1..],
        _ => inner,
    }
}

/// Preprocesses one chunk, falling back to the original text on failure.
/// The text rules run last, on whichever text will be synthesized.
pub fn prepare_chunk(
    index: usize,
    original: &str,
    preprocessor: Option<&dyn TextPreprocessor>,
) -> PreparedChunk {
    let started = Instant::now();
    let (text, outcome) = match preprocessor {
        None => (original.to_string(), PreprocessOutcome::Disabled),
        Some(preprocessor) => match preprocessor
            .preprocess(original)
            .and_then(|candidate| accept_preprocessed(original, &candidate))
        {
            Ok(text) => (text, PreprocessOutcome::Rewritten),
            Err(reason) => (original.to_string(), PreprocessOutcome::FellBack(reason)),
        },
    };
    PreparedChunk {
        index,
        text: apply_text_rules(&text),
        outcome,
        preprocess_ms: started.elapsed().as_millis() as u64,
    }
}

/// Starts the preprocessing thread and returns the receiving end. Chunks
/// arrive in order; the channel closes after the last chunk, or early when
/// `is_active` turns false or the receiver is dropped.
pub fn spawn_preprocess_pipeline<F>(
    chunks: Arc<Vec<String>>,
    preprocessor: Option<Arc<dyn TextPreprocessor>>,
    is_active: F,
    lookahead: usize,
) -> mpsc::Receiver<PreparedChunk>
where
    F: Fn() -> bool + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(lookahead);
    std::thread::spawn(move || {
        for (index, original) in chunks.iter().enumerate() {
            if !is_active() {
                return;
            }
            let prepared = prepare_chunk(index, original, preprocessor.as_deref());
            // A cancel during a slow call: drop the result instead of
            // handing it over.
            if !is_active() || tx.send(prepared).is_err() {
                return;
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    struct Upper {
        calls: Arc<AtomicUsize>,
        delay_ms: fn(&str) -> u64,
        fail_on: Option<&'static str>,
    }

    impl Upper {
        fn new() -> Self {
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
                delay_ms: |_| 0,
                fail_on: None,
            }
        }
    }

    impl TextPreprocessor for Upper {
        fn preprocess(&self, text: &str) -> Result<String, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis((self.delay_ms)(text)));
            if self.fail_on.is_some_and(|f| text.contains(f)) {
                return Err("timed out".into());
            }
            Ok(text.to_uppercase())
        }
    }

    fn chunks(items: &[&str]) -> Arc<Vec<String>> {
        Arc::new(items.iter().map(|s| s.to_string()).collect())
    }

    fn collect(rx: mpsc::Receiver<PreparedChunk>) -> Vec<PreparedChunk> {
        let mut out = Vec::new();
        while let Ok(chunk) = rx.recv_timeout(Duration::from_secs(5)) {
            out.push(chunk);
        }
        out
    }

    #[test]
    fn order_is_preserved_with_uneven_latency() {
        let mut upper = Upper::new();
        // Early chunks are the slowest: order must not depend on latency.
        upper.delay_ms = |t| if t.starts_with('a') { 40 } else { 1 };
        let input = chunks(&["a um", "b dois", "c tres", "d quatro"]);
        let prepared = collect(spawn_preprocess_pipeline(
            input,
            Some(Arc::new(upper)),
            || true,
            PREPROCESS_LOOKAHEAD,
        ));
        let texts: Vec<_> = prepared.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["A UM", "B DOIS", "C TRES", "D QUATRO"]);
        let indices: Vec<_> = prepared.iter().map(|c| c.index).collect();
        assert_eq!(indices, vec![0, 1, 2, 3]);
        assert!(prepared
            .iter()
            .all(|c| c.outcome == PreprocessOutcome::Rewritten));
    }

    #[test]
    fn failed_chunk_uses_its_original_text_and_the_read_goes_on() {
        let mut upper = Upper::new();
        upper.fail_on = Some("falha");
        let input = chunks(&["primeiro", "esse falha", "terceiro"]);
        let prepared = collect(spawn_preprocess_pipeline(
            input,
            Some(Arc::new(upper)),
            || true,
            PREPROCESS_LOOKAHEAD,
        ));
        assert_eq!(prepared.len(), 3);
        assert_eq!(prepared[0].text, "PRIMEIRO");
        assert_eq!(prepared[1].text, "esse falha");
        assert!(matches!(
            prepared[1].outcome,
            PreprocessOutcome::FellBack(_)
        ));
        assert_eq!(prepared[2].text, "TERCEIRO");
    }

    #[test]
    fn disabled_preprocessing_passes_chunks_through() {
        let input = chunks(&["R$ 0,00", "US$ 139"]);
        let prepared = collect(spawn_preprocess_pipeline(
            input,
            None,
            || true,
            PREPROCESS_LOOKAHEAD,
        ));
        let texts: Vec<_> = prepared.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["R$ 0,00", "US$ 139"]);
        assert!(prepared
            .iter()
            .all(|c| c.outcome == PreprocessOutcome::Disabled));
    }

    #[test]
    fn cancellation_mid_read_stops_the_pipeline() {
        let mut upper = Upper::new();
        upper.delay_ms = |_| 10;
        let calls = Arc::clone(&upper.calls);
        let active = Arc::new(AtomicBool::new(true));
        let input = chunks(&["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"]);
        let rx = spawn_preprocess_pipeline(
            input,
            Some(Arc::new(upper)),
            {
                let active = Arc::clone(&active);
                move || active.load(Ordering::SeqCst)
            },
            PREPROCESS_LOOKAHEAD,
        );
        let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(first.index, 0);
        active.store(false, Ordering::SeqCst);
        let rest = collect(rx);
        // At most what was already buffered or in flight when cancelled.
        assert!(rest.len() <= PREPROCESS_LOOKAHEAD + 1, "got {}", rest.len());
        thread::sleep(Duration::from_millis(50));
        assert!(calls.load(Ordering::SeqCst) <= 1 + PREPROCESS_LOOKAHEAD + 1);
    }

    #[test]
    fn dropping_the_receiver_stops_the_preprocessor() {
        let mut upper = Upper::new();
        upper.delay_ms = |_| 5;
        let calls = Arc::clone(&upper.calls);
        let input = chunks(&["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"]);
        let rx =
            spawn_preprocess_pipeline(input, Some(Arc::new(upper)), || true, PREPROCESS_LOOKAHEAD);
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(rx);
        thread::sleep(Duration::from_millis(100));
        assert!(calls.load(Ordering::SeqCst) <= 1 + PREPROCESS_LOOKAHEAD + 1);
    }

    #[test]
    fn next_chunk_is_preprocessed_while_the_current_one_is_synthesized() {
        let mut upper = Upper::new();
        upper.delay_ms = |_| 30;
        let input = chunks(&["um", "dois", "tres"]);
        let rx =
            spawn_preprocess_pipeline(input, Some(Arc::new(upper)), || true, PREPROCESS_LOOKAHEAD);
        let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(first.index, 0);
        // "Synthesize" chunk 0 for longer than one preprocessing call.
        thread::sleep(Duration::from_millis(120));
        let asked = Instant::now();
        let second = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(second.index, 1);
        assert!(
            asked.elapsed() < Duration::from_millis(15),
            "chunk 1 was not ready: waited {:?}",
            asked.elapsed()
        );
        assert!(second.preprocess_ms >= 25);
    }

    #[test]
    fn accepts_a_plain_rewrite() {
        assert_eq!(
            accept_preprocessed("Custa R$ 0,00.", "  Custa zero reais.\n").unwrap(),
            "Custa zero reais."
        );
    }

    #[test]
    fn rejects_empty_and_runaway_output() {
        assert!(accept_preprocessed("Oi.", "   ").is_err());
        let runaway = "Claro! Aqui está o texto reescrito para leitura em voz alta. ".repeat(10);
        assert!(accept_preprocessed("Oi.", &runaway).is_err());
        // Expanding numbers and acronyms legitimately grows the text a lot.
        assert!(accept_preprocessed("US$ 139", "cento e trinta e nove dólares").is_ok());
    }

    #[test]
    fn strips_reasoning_blocks_and_code_fences() {
        assert_eq!(
            accept_preprocessed("Oi.", "<think>pensando</think>\nOlá.").unwrap(),
            "Olá."
        );
        assert_eq!(
            accept_preprocessed("Oi.", "```\nOlá.\n```").unwrap(),
            "Olá."
        );
    }

    #[test]
    fn prepare_chunk_reports_fallback_reason() {
        let mut upper = Upper::new();
        upper.fail_on = Some("x");
        let chunk = prepare_chunk(3, "x", Some(&upper));
        assert_eq!(chunk.index, 3);
        assert_eq!(chunk.text, "x");
        assert_eq!(
            chunk.outcome,
            PreprocessOutcome::FellBack("timed out".into())
        );
    }
}

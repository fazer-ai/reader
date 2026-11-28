//! Per-chunk timing log lines: how long each chunk spent in preprocessing
//! and synthesis, when it was queued and when it actually started playing
//! (with the silence before it, if playback had to wait).
//!
//! All times are milliseconds since the read started, so one read's lines
//! line up: `grep "TTS chunk"` in the log shows the whole pipeline.

use crate::preprocess::pipeline::PreprocessOutcome;

/// Silences shorter than this are scheduling noise, not audible gaps.
pub const AUDIBLE_GAP_MS: u64 = 20;

pub struct ChunkTiming<'a> {
    pub index: usize,
    pub total: usize,
    pub preprocess_ms: u64,
    pub outcome: &'a PreprocessOutcome,
    pub synth_ms: u64,
    /// From the synthesis request to its first audio, for engines that
    /// stream (the chunk could start playing then).
    pub first_audio_ms: Option<u64>,
    pub audio_secs: f32,
    /// When the chunk's audio was appended to the player.
    pub queued_at_ms: u64,
}

pub fn outcome_label(outcome: &PreprocessOutcome) -> String {
    match outcome {
        PreprocessOutcome::Disabled => "off".to_string(),
        PreprocessOutcome::Rewritten => "rewritten".to_string(),
        PreprocessOutcome::Cached => "cached".to_string(),
        PreprocessOutcome::FellBack(reason) => format!("fallback: {reason}"),
    }
}

pub fn format_chunk_timing(timing: &ChunkTiming) -> String {
    let first_audio = timing
        .first_audio_ms
        .map(|ms| format!(" (first audio {ms}ms)"))
        .unwrap_or_default();
    format!(
        "TTS chunk {}/{}: preprocess {}ms ({}), synth {}ms{}, audio {:.2}s, queued at +{}ms",
        timing.index + 1,
        timing.total,
        timing.preprocess_ms,
        outcome_label(timing.outcome),
        timing.synth_ms,
        first_audio,
        timing.audio_secs,
        timing.queued_at_ms,
    )
}

pub fn format_chunk_playback(
    index: usize,
    total: usize,
    started_at_ms: u64,
    gap_ms: u64,
) -> String {
    let mut line = format!(
        "TTS chunk {}/{} started playing at +{}ms",
        index + 1,
        total,
        started_at_ms
    );
    if gap_ms >= AUDIBLE_GAP_MS {
        line.push_str(&format!(" after a {gap_ms}ms gap"));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_line_has_every_stage() {
        let outcome = PreprocessOutcome::Rewritten;
        let line = format_chunk_timing(&ChunkTiming {
            index: 1,
            total: 5,
            preprocess_ms: 120,
            outcome: &outcome,
            synth_ms: 800,
            first_audio_ms: None,
            audio_secs: 3.2,
            queued_at_ms: 1500,
        });
        assert_eq!(
            line,
            "TTS chunk 2/5: preprocess 120ms (rewritten), synth 800ms, audio 3.20s, queued at +1500ms"
        );
    }

    #[test]
    fn streamed_chunk_reports_its_first_audio() {
        let outcome = PreprocessOutcome::Disabled;
        let line = format_chunk_timing(&ChunkTiming {
            index: 0,
            total: 2,
            preprocess_ms: 0,
            outcome: &outcome,
            synth_ms: 2400,
            first_audio_ms: Some(180),
            audio_secs: 6.0,
            queued_at_ms: 2500,
        });
        assert_eq!(
            line,
            "TTS chunk 1/2: preprocess 0ms (off), synth 2400ms (first audio 180ms), audio 6.00s, queued at +2500ms"
        );
    }

    #[test]
    fn outcome_labels() {
        assert_eq!(outcome_label(&PreprocessOutcome::Disabled), "off");
        assert_eq!(outcome_label(&PreprocessOutcome::Rewritten), "rewritten");
        assert_eq!(outcome_label(&PreprocessOutcome::Cached), "cached");
        assert_eq!(
            outcome_label(&PreprocessOutcome::FellBack("timed out".into())),
            "fallback: timed out"
        );
    }

    #[test]
    fn playback_line_reports_audible_gaps_only() {
        assert_eq!(
            format_chunk_playback(0, 3, 2900, 0),
            "TTS chunk 1/3 started playing at +2900ms"
        );
        assert_eq!(
            format_chunk_playback(2, 3, 9000, AUDIBLE_GAP_MS - 1),
            "TTS chunk 3/3 started playing at +9000ms"
        );
        assert_eq!(
            format_chunk_playback(2, 3, 9000, 350),
            "TTS chunk 3/3 started playing at +9000ms after a 350ms gap"
        );
    }
}

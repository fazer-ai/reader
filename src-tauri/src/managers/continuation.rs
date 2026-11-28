//! Automatic continuation of a read with the current selection.
//!
//! When the last chunk of a read starts playing, the selection is read once,
//! cleanly (the macOS Accessibility API, the Linux PRIMARY selection: never
//! the clipboard nor a synthetic copy). If it holds a text other than the
//! one being read, the read goes on with it on the same output, so the new
//! text follows the current one without a pause. Otherwise the read drains
//! and ends as usual.
//!
//! The continuation is an extension of the same request: stop, cancel and a
//! model switch end it like any read. Its preprocessing gets a fresh cancel
//! token, registered under the request lock (see [`renew_read_token`]).

use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use log::debug;

use crate::managers::request_state::RequestState;
use crate::preprocess::CancelToken;

/// Longest the selection read may take before the read just ends.
pub const SELECTION_READ_DEADLINE: Duration = Duration::from_millis(300);

/// What a clean read of the selection found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionRead {
    Text(String),
    /// The app answered: nothing is selected.
    Empty,
    /// No answer (timeout, an accessibility error, this app in front, no
    /// clean read on this platform): what is selected is not known.
    Unknown,
}

/// Where the text selected in other apps comes from.
pub trait SelectionSource: Send + Sync {
    /// The selection, read without touching the clipboard or sending keys.
    fn clean_selection(&self) -> SelectionRead;
    /// The clean read the speak shortcut tries first, without the
    /// continuation's time budget and own-app filter. (Only macOS's
    /// shortcut tries a clean read first.)
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn shortcut_clean_selection(&self) -> SelectionRead {
        self.clean_selection()
    }
    /// The selection through a synthetic copy (Cmd+C, Ctrl+C) and the
    /// clipboard. Only the shortcut may use it, never a continuation.
    fn clipboard_selection(&self) -> Option<String>;
}

/// The audio queued on the output.
pub trait PlaybackQueue {
    /// Sources appended and not finished yet, the one playing included.
    fn queued(&self) -> usize;
    /// Whether the last chunk queued has started playing: its first sample
    /// was consumed by the output (not while paused). The read counts the
    /// samples the output consumed, the same count its overlay follows.
    fn last_started(&self) -> bool;
}

/// The text a read continues with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextText {
    pub text: String,
    pub normalized: String,
}

/// What the selection read decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Continue(NextText),
    Disabled,
    NoSelection,
    SameText,
    /// The selection is what was already selected when the segment began
    /// (on Linux, PRIMARY keeps a text after it is deselected).
    Unchanged,
    /// What was selected when the segment began is unknown, so a fresh
    /// selection cannot be told from a stale one.
    Unverified,
    /// The selection could not be read now (see [`SelectionRead::Unknown`]).
    Unreadable,
    TimedOut,
    Cancelled,
}

/// How a segment of a read ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SegmentEnd {
    /// The audio drained: the read is over.
    Finished,
    /// The read was stopped.
    Cancelled,
    /// The read goes on with this text. The last chunk is still playing and
    /// the held-back tail was not flushed.
    Continue(NextText),
}

/// How the selection is looked at, at the end of a segment.
pub struct Lookup<'a> {
    pub source: &'a Arc<dyn SelectionSource>,
    /// The normalized text of the segment being read.
    pub current_normalized: &'a str,
    /// The normalized clean selection when the segment began, `""` when
    /// there was none, `None` when unknown (see [`Baseline`]). Only a
    /// selection that differs from it is new.
    pub baseline: Option<&'a str>,
    pub normalize: &'a dyn Fn(&str) -> String,
    pub deadline: Duration,
}

/// The clean selection when a read was accepted.
#[derive(Clone, Default)]
pub struct Baseline(Arc<OnceLock<String>>);

impl Baseline {
    /// The baseline from a read of the selection taken as the read was
    /// accepted (the shortcut's own clean read, or [`snapshot`]): a text
    /// or a confirmed empty selection is known, an unanswered read is
    /// unknown (never taken for an empty selection).
    pub fn from_read(read: SelectionRead, normalize: fn(&str) -> String) -> Self {
        match read {
            SelectionRead::Text(text) => Self::known(normalize(&text)),
            SelectionRead::Empty => Self::known(String::new()),
            SelectionRead::Unknown => Self::unknown(),
        }
    }

    /// An already known baseline (a continuation's own text).
    pub fn known(normalized: String) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(normalized);
        Self(Arc::new(cell))
    }

    /// No baseline: a continuation is never verified.
    pub fn unknown() -> Self {
        Self::default()
    }

    pub fn get(&self) -> Option<&str> {
        self.0.get().map(String::as_str)
    }
}

/// A clean read of the selection, taken now and waited for at most
/// `deadline` (on a helper thread, so a slow app cannot hold the caller):
/// `Unknown` if it does not answer in time.
/// (The macOS shortcut has a clean read of its own, see
/// `actions::selection_for_shortcut`.)
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn snapshot(source: &Arc<dyn SelectionSource>, deadline: Duration) -> SelectionRead {
    let (tx, rx) = mpsc::channel();
    let source = Arc::clone(source);
    thread::spawn(move || {
        let _ = tx.send(source.clean_selection());
    });
    rx.recv_timeout(deadline).unwrap_or(SelectionRead::Unknown)
}

/// Ends a segment whose chunks were all appended to `queue`: waits for its
/// last chunk to start playing, then, if `enabled()` (asked only then),
/// reads the selection once. A text other than the one read and than the
/// selection when the segment began is returned to continue with. Otherwise `flush` appends what was held back and the audio drains.
pub fn end_segment(
    queue: &dyn PlaybackQueue,
    enabled: impl FnOnce() -> bool,
    lookup: Lookup<'_>,
    flush: impl FnOnce(),
    is_active: &dyn Fn() -> bool,
    poll: Duration,
) -> SegmentEnd {
    // Started means its first sample was played: a pause before then (or
    // a queue waiting on synthesis) holds the lookup back.
    while !queue.last_started() {
        if !is_active() {
            return SegmentEnd::Cancelled;
        }
        thread::sleep(poll);
    }
    if !is_active() {
        return SegmentEnd::Cancelled;
    }
    let decision = if enabled() {
        read_next_text(&lookup, is_active, poll)
    } else {
        Decision::Disabled
    };
    match decision {
        Decision::Continue(next) => return SegmentEnd::Continue(next),
        Decision::Cancelled => return SegmentEnd::Cancelled,
        other => debug!("No continuation: {:?}", other),
    }
    flush();
    if drain(queue, is_active, poll) {
        SegmentEnd::Finished
    } else {
        SegmentEnd::Cancelled
    }
}

/// Waits for `queue` to drain. `false` if the read was stopped first.
pub fn drain(queue: &dyn PlaybackQueue, is_active: &dyn Fn() -> bool, poll: Duration) -> bool {
    loop {
        if !is_active() {
            return false;
        }
        if queue.queued() == 0 {
            return true;
        }
        thread::sleep(poll);
    }
}

/// Reads the selection once, on a helper thread, for at most
/// `lookup.deadline`, and compares it with the text being read. A stop
/// while waiting cancels; the read's answer is then dropped.
pub fn read_next_text(
    lookup: &Lookup<'_>,
    is_active: &dyn Fn() -> bool,
    poll: Duration,
) -> Decision {
    let Some(baseline) = lookup.baseline else {
        return Decision::Unverified;
    };
    let (tx, rx) = mpsc::channel();
    let source = Arc::clone(lookup.source);
    thread::spawn(move || {
        let _ = tx.send(source.clean_selection());
    });
    let started = Instant::now();
    let selection = loop {
        let left = lookup.deadline.saturating_sub(started.elapsed());
        match rx.recv_timeout(poll.min(left)) {
            Ok(selection) => break selection,
            // The reader panicked.
            Err(mpsc::RecvTimeoutError::Disconnected) => break SelectionRead::Unknown,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !is_active() {
                    return Decision::Cancelled;
                }
                if started.elapsed() >= lookup.deadline {
                    return Decision::TimedOut;
                }
            }
        }
    };
    if !is_active() {
        return Decision::Cancelled;
    }
    let text = match selection {
        SelectionRead::Text(text) => text,
        SelectionRead::Empty => return Decision::NoSelection,
        SelectionRead::Unknown => return Decision::Unreadable,
    };
    let normalized = (lookup.normalize)(&text);
    if normalized.trim().is_empty() {
        return Decision::NoSelection;
    }
    if normalized == lookup.current_normalized {
        return Decision::SameText;
    }
    if normalized == baseline {
        return Decision::Unchanged;
    }
    Decision::Continue(NextText { text, normalized })
}

/// A fresh cancel token for the continuation of `request_id`, registered
/// as the read's token under the request lock: a stop either came first
/// (`None`, nothing is prepared) or comes after and cancels it. The token
/// it replaces is cancelled (the previous segment's preprocessing is over).
pub fn renew_read_token(
    requests: &RequestState,
    read_cancel: &Mutex<Option<(u64, CancelToken)>>,
    request_id: u64,
) -> Option<CancelToken> {
    requests.with_owned(request_id, || {
        let token = CancelToken::new();
        let previous = read_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace((request_id, token.clone()));
        if let Some((_, previous)) = previous {
            previous.cancel();
        }
        token
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    const POLL: Duration = Duration::from_millis(2);

    /// A queue that plays one source per poll. While `paused` is set, the
    /// last source sits in the queue without starting.
    struct FakeQueue {
        queued: AtomicUsize,
        paused: Arc<AtomicBool>,
    }

    impl FakeQueue {
        fn with(n: usize) -> Self {
            Self {
                queued: AtomicUsize::new(n),
                paused: Arc::new(AtomicBool::new(false)),
            }
        }

        fn advance(&self) -> usize {
            let n = self.queued.load(Ordering::SeqCst);
            let floor = if self.paused.load(Ordering::SeqCst) {
                1
            } else {
                0
            };
            if n > floor {
                self.queued.store(n - 1, Ordering::SeqCst);
            }
            n
        }
    }

    impl PlaybackQueue for FakeQueue {
        fn queued(&self) -> usize {
            self.advance()
        }

        fn last_started(&self) -> bool {
            self.advance() <= 1 && !self.paused.load(Ordering::SeqCst)
        }
    }

    /// A selection with call counters. `block` holds the clean read until
    /// released.
    #[derive(Default)]
    struct FakeSelection {
        text: Option<String>,
        /// The read gets no answer (a timeout, an AX error).
        unknown: bool,
        clean_calls: AtomicUsize,
        clipboard_calls: AtomicUsize,
        block: Option<Arc<AtomicBool>>,
    }

    impl FakeSelection {
        fn with(text: Option<&str>) -> Arc<Self> {
            Arc::new(Self {
                text: text.map(str::to_string),
                ..Default::default()
            })
        }
    }

    impl SelectionSource for FakeSelection {
        fn clean_selection(&self) -> SelectionRead {
            self.clean_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(block) = &self.block {
                while block.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            if self.unknown {
                return SelectionRead::Unknown;
            }
            self.text
                .clone()
                .map_or(SelectionRead::Empty, SelectionRead::Text)
        }

        fn clipboard_selection(&self) -> Option<String> {
            self.clipboard_calls.fetch_add(1, Ordering::SeqCst);
            Some("copied through the clipboard".into())
        }
    }

    fn normalize(text: &str) -> String {
        crate::text_normalization::normalize_text_for_tts(text)
    }

    /// Runs the end of a segment reading "First text." with `queued`
    /// sources left, and reports how it ended and whether it flushed.
    fn run(
        fake: &Arc<FakeSelection>,
        enabled: bool,
        queued: usize,
        is_active: &dyn Fn() -> bool,
    ) -> (SegmentEnd, bool) {
        run_with_baseline(fake, enabled, queued, is_active, Some(""))
    }

    fn run_with_baseline(
        fake: &Arc<FakeSelection>,
        enabled: bool,
        queued: usize,
        is_active: &dyn Fn() -> bool,
        baseline: Option<&str>,
    ) -> (SegmentEnd, bool) {
        let source: Arc<dyn SelectionSource> = fake.clone();
        let current = normalize("First text.");
        let queue = FakeQueue::with(queued);
        let mut flushed = false;
        let end = end_segment(
            &queue,
            || enabled,
            Lookup {
                source: &source,
                current_normalized: &current,
                baseline,
                normalize: &normalize,
                deadline: SELECTION_READ_DEADLINE,
            },
            || flushed = true,
            is_active,
            POLL,
        );
        (end, flushed)
    }

    #[test]
    fn continues_with_a_new_selection_once_the_last_chunk_plays() {
        let fake = FakeSelection::with(Some("  Second text, now selected. "));
        let (end, flushed) = run(&fake, true, 4, &|| true);
        let SegmentEnd::Continue(next) = end else {
            panic!("expected a continuation, got {end:?}");
        };
        assert_eq!(next.text, "  Second text, now selected. ");
        assert_eq!(next.normalized, normalize("Second text, now selected."));
        // The tail is kept for the crossfade into the next text.
        assert!(!flushed);
        // Read once, not polled.
        assert_eq!(fake.clean_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_selection_is_read_only_when_the_last_chunk_starts() {
        let queue = FakeQueue::with(5);
        let fake = FakeSelection::with(Some("Other text."));
        let source: Arc<dyn SelectionSource> = fake.clone();
        let seen_at = Mutex::new(None);
        let end = end_segment(
            &queue,
            || {
                *seen_at.lock().unwrap() = Some(queue.queued.load(Ordering::SeqCst));
                true
            },
            Lookup {
                source: &source,
                current_normalized: "First text.",
                baseline: Some(""),
                normalize: &normalize,
                deadline: SELECTION_READ_DEADLINE,
            },
            || {},
            &|| true,
            POLL,
        );
        assert!(matches!(end, SegmentEnd::Continue(_)));
        // The queue held at most the last chunk when it was asked.
        assert!(seen_at.lock().unwrap().unwrap() <= 1);
    }

    #[test]
    fn the_same_text_is_not_read_again() {
        // Same text after normalization (spacing, a Markdown mark).
        let fake = FakeSelection::with(Some("  First   text. "));
        let (end, flushed) = run(&fake, true, 3, &|| true);
        assert_eq!(end, SegmentEnd::Finished);
        assert!(flushed);
        assert_eq!(fake.clean_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn no_selection_ends_the_read() {
        for text in [None, Some("   \n ")] {
            let fake = FakeSelection::with(text);
            let (end, flushed) = run(&fake, true, 2, &|| true);
            assert_eq!(end, SegmentEnd::Finished, "{text:?}");
            assert!(flushed);
        }
    }

    #[test]
    fn disabled_does_not_read_the_selection() {
        let fake = FakeSelection::with(Some("Another text."));
        let (end, flushed) = run(&fake, false, 3, &|| true);
        assert_eq!(end, SegmentEnd::Finished);
        assert!(flushed);
        assert_eq!(fake.clean_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_slow_selection_read_times_out_and_the_read_ends() {
        let block = Arc::new(AtomicBool::new(true));
        let fake = Arc::new(FakeSelection {
            text: Some("Late text.".into()),
            block: Some(Arc::clone(&block)),
            ..Default::default()
        });
        let source: Arc<dyn SelectionSource> = fake.clone();
        let started = Instant::now();
        let decision = read_next_text(
            &Lookup {
                source: &source,
                current_normalized: "First text.",
                baseline: Some(""),
                normalize: &normalize,
                deadline: Duration::from_millis(30),
            },
            &|| true,
            POLL,
        );
        block.store(false, Ordering::SeqCst);
        assert_eq!(decision, Decision::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// Stop while the selection is being read: the read ends, and the text
    /// that arrives afterwards is not continued with.
    #[test]
    fn stop_during_the_selection_read_cancels_the_continuation() {
        let block = Arc::new(AtomicBool::new(true));
        let fake = Arc::new(FakeSelection {
            text: Some("Text selected meanwhile.".into()),
            block: Some(Arc::clone(&block)),
            ..Default::default()
        });
        let active = Arc::new(AtomicBool::new(true));
        let stopper = {
            let active = Arc::clone(&active);
            let fake = Arc::clone(&fake);
            let block = Arc::clone(&block);
            thread::spawn(move || {
                while fake.clean_calls.load(Ordering::SeqCst) == 0 {
                    thread::sleep(Duration::from_millis(1));
                }
                active.store(false, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(5));
                block.store(false, Ordering::SeqCst);
            })
        };
        let (end, flushed) = run(&fake, true, 2, &|| active.load(Ordering::SeqCst));
        stopper.join().unwrap();
        assert_eq!(end, SegmentEnd::Cancelled);
        assert!(!flushed);
    }

    /// Stop while the next text is prepared: the continuation's token is
    /// the read's token, so the stop cancels its preprocessing; and once
    /// stopped, no continuation token is handed out.
    #[test]
    fn stop_during_the_preparation_cancels_it() {
        let requests = RequestState::new();
        let read_cancel = Mutex::new(None);
        let id = requests.begin();
        let first = CancelToken::new();
        *read_cancel.lock().unwrap() = Some((id, first.clone()));

        let next = renew_read_token(&requests, &read_cancel, id).expect("active read");
        assert!(first.is_cancelled(), "the first segment's token is retired");
        assert!(!next.is_cancelled());

        // What `TTSManager::stop_locked` does.
        requests.stop(|_| {
            if let Some((_, token)) = read_cancel.lock().unwrap().take() {
                token.cancel();
            }
        });
        assert!(next.is_cancelled());
        assert!(renew_read_token(&requests, &read_cancel, id).is_none());
    }

    /// The continuation never takes the copy path, whatever the selection
    /// holds, while the shortcut, given the same source, does.
    #[test]
    fn the_continuation_never_uses_the_clipboard_fallback() {
        let cases: [(Option<&str>, bool); 5] = [
            (Some("Second text."), true),
            (Some("First text."), true),
            (None, true),
            (Some("   "), true),
            (Some("Second text."), false),
        ];
        for (text, enabled) in cases {
            let fake = FakeSelection::with(text);
            let _ = run(&fake, enabled, 3, &|| true);
            assert_eq!(
                fake.clipboard_calls.load(Ordering::SeqCst),
                0,
                "{text:?} enabled={enabled}"
            );
        }
        // The spy is wired: without a clean selection, the shortcut copies.
        let fake = FakeSelection::with(None);
        let source: Arc<dyn SelectionSource> = fake.clone();
        let selection = crate::actions::selection_for_shortcut(&source, true);
        assert_eq!(
            selection.text.as_deref(),
            Some("copied through the clipboard")
        );
        assert_eq!(fake.clipboard_calls.load(Ordering::SeqCst), 1);
    }

    /// Paused with the last chunk queued but not started: the selection is
    /// looked at only once playback resumes and the chunk really starts.
    #[test]
    fn a_paused_last_chunk_delays_the_lookup() {
        let queue = FakeQueue::with(3);
        queue.paused.store(true, Ordering::SeqCst);
        let resumed = Arc::new(AtomicBool::new(false));
        let resumer = {
            let paused = Arc::clone(&queue.paused);
            let resumed = Arc::clone(&resumed);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(40));
                resumed.store(true, Ordering::SeqCst);
                paused.store(false, Ordering::SeqCst);
            })
        };
        let fake = FakeSelection::with(Some("Other text."));
        let source: Arc<dyn SelectionSource> = fake.clone();
        let asked_after_resume = Mutex::new(None);
        let end = end_segment(
            &queue,
            || {
                *asked_after_resume.lock().unwrap() = Some(resumed.load(Ordering::SeqCst));
                true
            },
            Lookup {
                source: &source,
                current_normalized: "First text.",
                baseline: Some(""),
                normalize: &normalize,
                deadline: SELECTION_READ_DEADLINE,
            },
            || {},
            &|| true,
            POLL,
        );
        resumer.join().unwrap();
        assert!(matches!(end, SegmentEnd::Continue(_)));
        assert_eq!(*asked_after_resume.lock().unwrap(), Some(true));
    }

    /// What was already selected when the read began (a stale PRIMARY on
    /// Linux) is not a new selection, even if it differs from the text.
    #[test]
    fn a_selection_unchanged_since_the_read_began_does_not_continue() {
        let fake = FakeSelection::with(Some("Old  highlighted text."));
        let old = normalize("Old highlighted text.");
        let (end, flushed) = run_with_baseline(&fake, true, 3, &|| true, Some(&old));
        assert_eq!(end, SegmentEnd::Finished);
        assert!(flushed);
    }

    /// Without the selection at the start, freshness cannot be told: no
    /// continuation, and the selection is not even read.
    #[test]
    fn an_unknown_baseline_does_not_continue() {
        let fake = FakeSelection::with(Some("Second text."));
        let (end, flushed) = run_with_baseline(&fake, true, 3, &|| true, None);
        assert_eq!(end, SegmentEnd::Finished);
        assert!(flushed);
        assert_eq!(fake.clean_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_baseline_is_the_read_taken_at_accept_and_unknown_is_never_empty() {
        assert_eq!(
            Baseline::from_read(
                SelectionRead::Text("  Already   selected. ".into()),
                normalize
            )
            .get(),
            Some(normalize("Already selected.").as_str())
        );
        assert_eq!(
            Baseline::from_read(SelectionRead::Empty, normalize).get(),
            Some("")
        );
        let unknown = Baseline::from_read(SelectionRead::Unknown, normalize);
        assert_eq!(unknown.get(), None, "unknown, never \"nothing selected\"");
        // The read of A began while the app did not answer about the
        // selection B it already had; later it answers with the same B,
        // which is not taken for a new selection.
        let answering = FakeSelection::with(Some("Already selected."));
        let (end, flushed) = run_with_baseline(&answering, true, 2, &|| true, unknown.get());
        assert_eq!(end, SegmentEnd::Finished);
        assert!(flushed);
        assert_eq!(Baseline::known("x".into()).get(), Some("x"));
    }

    /// The user speaks A, then selects B before the read gets far: B is
    /// new, whatever happens to scheduling after the read was accepted.
    #[test]
    fn a_selection_made_after_the_read_was_accepted_is_continued_with() {
        // The shortcut read A cleanly: that read is the baseline.
        let baseline = Baseline::from_read(SelectionRead::Text("First text.".into()), normalize);
        let later = FakeSelection::with(Some("Second text, selected later."));
        let (end, _) = run_with_baseline(&later, true, 2, &|| true, baseline.get());
        assert!(matches!(end, SegmentEnd::Continue(_)), "{end:?}");
    }

    #[test]
    fn a_snapshot_waits_at_most_its_deadline_and_never_after() {
        let fake = FakeSelection::with(Some("Selected."));
        let source: Arc<dyn SelectionSource> = fake.clone();
        assert_eq!(
            snapshot(&source, Duration::from_millis(200)),
            SelectionRead::Text("Selected.".into())
        );
        // An app that does not answer in time: unknown, and the caller is
        // not held. Whatever it answers later is not used.
        let block = Arc::new(AtomicBool::new(true));
        let slow = Arc::new(FakeSelection {
            text: Some("Selected later.".into()),
            block: Some(Arc::clone(&block)),
            ..Default::default()
        });
        let source: Arc<dyn SelectionSource> = slow.clone();
        let started = Instant::now();
        assert_eq!(
            snapshot(&source, Duration::from_millis(50)),
            SelectionRead::Unknown
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        block.store(false, Ordering::SeqCst);
        assert_eq!(fake.clipboard_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_selection_that_cannot_be_read_at_the_end_does_not_continue() {
        let fake = Arc::new(FakeSelection {
            text: Some("Another text.".into()),
            unknown: true,
            ..Default::default()
        });
        let (end, flushed) = run(&fake, true, 2, &|| true);
        assert_eq!(end, SegmentEnd::Finished);
        assert!(flushed);
    }

    #[test]
    fn drain_waits_for_the_queue_or_a_stop() {
        assert!(drain(&FakeQueue::with(3), &|| true, POLL));
        assert!(!drain(&FakeQueue::with(3), &|| false, POLL));
    }
}

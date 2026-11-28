//! Reads end to end without the app: the remote engine streaming PCM from a
//! local server, the player consumed by a fake output device, the
//! continuation with a fake selection, and the local preprocessing cache.

use super::*;
use crate::model_families::openai_compatible::RemoteEngine;
use crate::model_families::remote_config::RemoteConfig;
use crate::preprocess::cache::{cache_key, KeyParts, PreprocessCache};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicUsize;

/// Samples of audio the fake server makes per character of input (10 ms
/// at 24 kHz).
const SAMPLES_PER_CHAR: usize = 240;
/// PCM is written in pieces of 40 ms.
const PIECE_SAMPLES: usize = 960;
const TIMEOUT: Duration = Duration::from_secs(20);

const FIRST: &str = "The first text is read aloud here. It has a second sentence, \
                     and a third one that closes the paragraph.";
const SECOND: &str = "Then the reader selects another passage. It follows right away.";

/// A speech server streaming PCM for every request, recording the texts
/// asked for.
struct SpeechServer {
    url: String,
    inputs: Arc<Mutex<Vec<String>>>,
    /// Delay between two pieces of a response.
    piece_delay_ms: Arc<AtomicU64>,
}

impl SpeechServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let inputs: Arc<Mutex<Vec<String>>> = Arc::default();
        let piece_delay_ms = Arc::new(AtomicU64::new(0));
        {
            let inputs = Arc::clone(&inputs);
            let piece_delay_ms = Arc::clone(&piece_delay_ms);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else {
                        return;
                    };
                    let inputs = Arc::clone(&inputs);
                    let delay = Duration::from_millis(piece_delay_ms.load(Ordering::SeqCst));
                    thread::spawn(move || serve_speech(stream, &inputs, delay));
                }
            });
        }
        Self {
            url,
            inputs,
            piece_delay_ms,
        }
    }

    fn inputs(&self) -> Vec<String> {
        self.inputs.lock().unwrap().clone()
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buf = [0_u8; 4096];
    loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        request.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&request).into_owned();
        if let Some(end) = text.find("\r\n\r\n") {
            let len = text
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            if request.len() >= end + 4 + len {
                break;
            }
        }
        if n == 0 {
            break;
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

fn serve_speech(mut stream: TcpStream, inputs: &Mutex<Vec<String>>, delay: Duration) {
    let request = read_request(&mut stream);
    let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
    let input = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["input"].as_str().map(str::to_string))
        .unwrap_or_default();
    let samples = input.chars().count() * SAMPLES_PER_CHAR;
    inputs.lock().unwrap().push(input);
    let head = "HTTP/1.1 200 OK\r\nContent-Type: audio/pcm\r\n\
                Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    let mut left = samples;
    while left > 0 {
        let n = left.min(PIECE_SAMPLES);
        left -= n;
        let piece: Vec<u8> = (0..n).flat_map(|_| 3000_i16.to_le_bytes()).collect();
        let mut frame = format!("{:x}\r\n", piece.len()).into_bytes();
        frame.extend_from_slice(&piece);
        frame.extend_from_slice(b"\r\n");
        if stream
            .write_all(&frame)
            .and_then(|_| stream.flush())
            .is_err()
        {
            return;
        }
        thread::sleep(delay);
    }
    let _ = stream.write_all(b"0\r\n\r\n");
}

/// An output device pulling the player's samples at real time, and
/// counting the gaps: the player ran dry after audio, then got more.
struct Device {
    player: Arc<Player>,
    stop: Arc<AtomicBool>,
    gaps: Arc<AtomicUsize>,
}

impl Device {
    fn start() -> Self {
        let (player, mut queue) = rodio::Player::new();
        let player = Arc::new(player);
        let stop = Arc::new(AtomicBool::new(false));
        let gaps = Arc::new(AtomicUsize::new(0));
        {
            let player = Arc::clone(&player);
            let stop = Arc::clone(&stop);
            let gaps = Arc::clone(&gaps);
            thread::spawn(move || {
                let mut had_audio = false;
                let mut dry = false;
                while !stop.load(Ordering::SeqCst) {
                    let empty = player.empty();
                    if had_audio && empty {
                        dry = true;
                    } else if !empty {
                        if dry && !player.is_paused() {
                            gaps.fetch_add(1, Ordering::SeqCst);
                        }
                        dry = false;
                        had_audio |= !player.is_paused();
                    }
                    for _ in 0..240 {
                        queue.next();
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            });
        }
        Self { player, stop, gaps }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The selection in the app in front, changed by the test.
#[derive(Default)]
struct FakeSelection(Mutex<Option<String>>);

impl FakeSelection {
    fn select(&self, text: &str) {
        *self.0.lock().unwrap() = Some(text.to_string());
    }
}

impl SelectionSource for FakeSelection {
    fn clean_selection(&self) -> continuation::SelectionRead {
        self.0.lock().unwrap().clone().map_or(
            continuation::SelectionRead::Empty,
            continuation::SelectionRead::Text,
        )
    }

    fn clipboard_selection(&self) -> Option<String> {
        panic!("a continuation never uses the clipboard");
    }
}

/// The app around the read: records what it was told.
struct FakeHost {
    events: Mutex<Vec<String>>,
    continue_on: AtomicBool,
    model: Mutex<String>,
    preprocessor: Option<Arc<dyn TextPreprocessor>>,
}

impl FakeHost {
    fn new(preprocessor: Option<Arc<dyn TextPreprocessor>>) -> Self {
        Self {
            events: Mutex::default(),
            continue_on: AtomicBool::new(true),
            model: Mutex::new("remote".into()),
            preprocessor,
        }
    }

    fn push(&self, event: String) {
        self.events.lock().unwrap().push(event);
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn position(&self, event: &str) -> Option<usize> {
        self.events().iter().position(|e| e == event)
    }
}

impl ReadHost for FakeHost {
    fn emit_error(&self, message: &str) {
        self.push(format!("error: {message}"));
    }

    fn show_speaking(&self, text: Option<String>) {
        self.push(format!("show: {}", text.unwrap_or_default()));
    }

    fn hide_overlay(&self) {
        self.push("hide".into());
    }

    fn emit_overlay_text(&self, text: &str) {
        self.push(format!("text: {text}"));
    }

    fn emit_continuation(&self, pending: bool) {
        self.push(format!("continuation: {pending}"));
    }

    fn register_play_pause(&self) {}

    fn unregister_play_pause(&self) {}

    fn play_cue(&self, _sound: audio_feedback::SoundType, _keep_going: &dyn Fn() -> bool) {}

    fn continue_with_selection(&self) -> bool {
        self.continue_on.load(Ordering::SeqCst)
    }

    fn selected_model_id(&self) -> String {
        self.model.lock().unwrap().clone()
    }

    fn prepare_segment(
        &self,
        request_id: u64,
        normalized: &str,
        shorten_first_chunk: bool,
        limits: ChunkLimits,
        cancel: &CancelToken,
    ) -> (Arc<Vec<String>>, ChunkSource) {
        segment_source(
            request_id,
            normalized,
            shorten_first_chunk,
            limits,
            Vec::new(),
            cancel,
            |_| self.preprocessor.clone(),
        )
    }

    fn history(&self) -> Option<Arc<dyn HistoryStore>> {
        None
    }

    fn unload_after(&self, _request_id: u64) {
        self.push("unload".into());
    }
}

/// A preprocessor that returns its input, looks results up in a real
/// cache first, and counts the texts it was asked to rewrite.
struct CachingPreprocessor {
    cache: Arc<PreprocessCache>,
    asked: Mutex<Vec<String>>,
}

fn key(text: &str) -> String {
    cache_key(
        text,
        &KeyParts {
            system_prompt: "p",
            model: "m",
            endpoint: "http://127.0.0.1:1/v1/chat/completions",
            credential: None,
        },
    )
}

impl TextPreprocessor for CachingPreprocessor {
    fn preprocess(&self, text: &str, _cancel: &CancelToken) -> Result<String, String> {
        self.asked.lock().unwrap().push(text.to_string());
        Ok(text.to_string())
    }

    fn cached(&self, text: &str) -> Option<String> {
        self.cache.get(&key(text))
    }

    fn store(&self, text: &str, accepted: &str) {
        self.cache.put(&key(text), accepted);
    }
}

/// A loaded remote engine, the manager's shared state and the fakes.
struct Harness {
    server: SpeechServer,
    slot: Arc<EngineSlot<TtsEngine>>,
    requests: Arc<RequestState>,
    lifecycle: Arc<AtomicU8>,
    current_sink: Arc<Mutex<Option<ActiveSink>>>,
    read_cancel: Arc<Mutex<Option<(u64, CancelToken)>>>,
    device: Device,
    host: Arc<FakeHost>,
    selection: Arc<FakeSelection>,
}

impl Harness {
    fn new(preprocessor: Option<Arc<dyn TextPreprocessor>>) -> Self {
        let server = SpeechServer::start();
        let config: RemoteConfig = serde_json::from_value(serde_json::json!({
            "base_url": server.url,
            "model": "tts-1",
            "voice": "alloy",
            "timeout_secs": 10,
        }))
        .unwrap();
        let engine: TtsEngine = Box::new(RemoteEngine::for_tests(config).unwrap());
        assert!(engine.streams());
        let slot: Arc<EngineSlot<TtsEngine>> = Arc::new(EngineSlot::new());
        let generation = slot.begin_load().unwrap();
        assert!(slot
            .publish(generation, "remote".into(), vec![], engine)
            .is_ok());
        slot.end_load(generation);
        Self {
            server,
            slot,
            requests: Arc::new(RequestState::new()),
            lifecycle: Arc::new(AtomicU8::new(TtsLifecycleState::Idle as u8)),
            current_sink: Arc::default(),
            read_cancel: Arc::default(),
            device: Device::start(),
            host: Arc::new(FakeHost::new(preprocessor)),
            selection: Arc::default(),
        }
    }

    /// Starts reading `text`, with nothing selected when it begins.
    fn start(&self, text: &str) -> thread::JoinHandle<()> {
        let request_id = self.requests.begin();
        self.lifecycle
            .store(TtsLifecycleState::Processing as u8, Ordering::SeqCst);
        let cancel = CancelToken::new();
        *self.read_cancel.lock().unwrap() = Some((request_id, cancel.clone()));
        self.device.player.pause();
        *self.current_sink.lock().unwrap() = Some(ActiveSink {
            request_id,
            sink: Arc::clone(&self.device.player),
            cue_playing: true,
        });
        let (read_generation, read_model_id) = self.slot.loaded().unwrap();
        let normalized = normalize_text_for_tts(text);
        let (chunks, source) = self.host.prepare_segment(
            request_id,
            &normalized,
            true,
            STREAMING_CHUNK_LIMITS,
            &cancel,
        );
        let ctx = ReadContext {
            slot: Arc::clone(&self.slot),
            requests: Arc::clone(&self.requests),
            generation: Arc::clone(&self.requests.generation),
            active_request: Arc::clone(&self.requests.active),
            lifecycle_state: Arc::clone(&self.lifecycle),
            current_sink: Arc::clone(&self.current_sink),
            read_cancel: Arc::clone(&self.read_cancel),
            request_id,
            read_generation,
            read_model_id,
            sink: Arc::clone(&self.device.player),
            started_at: Instant::now(),
            streaming: true,
            limits: STREAMING_CHUNK_LIMITS,
            speed: 1.0,
            voice: "alloy".into(),
            style_index: estimate_kokoro_style_index(&chunks),
            shorten_first_chunk: true,
            is_preview: false,
            selection: self.selection.clone(),
            baseline: continuation::Baseline::known(String::new()),
        };
        let segment = Segment {
            text: text.to_string(),
            normalized,
            chunks,
            source,
        };
        let host: Arc<dyn ReadHost> = self.host.clone();
        thread::spawn(move || play_read(ctx, segment, host))
    }

    /// Stops the read like the manager does (stop, cancel, model switch):
    /// ownership first, under the request lock, then the player.
    fn stop(&self) {
        self.requests.stop(|_| {
            if let Some((_, token)) = self.read_cancel.lock().unwrap().take() {
                token.cancel();
            }
            self.lifecycle
                .store(TtsLifecycleState::Idle as u8, Ordering::SeqCst);
            if let Some(active) = self.current_sink.lock().unwrap().take() {
                active.sink.stop();
            }
        });
    }

    fn wait_for(&self, what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(
                started.elapsed() < TIMEOUT,
                "timed out waiting for {what}; events: {:?}; inputs: {:?}",
                self.host.events(),
                self.server.inputs()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn join(&self, read: thread::JoinHandle<()>) {
        self.wait_for("the read to end", || read.is_finished());
        read.join().unwrap();
    }

    /// Whether the server was asked for a chunk of `text`.
    fn asked_for(&self, text: &str) -> bool {
        self.server
            .inputs()
            .iter()
            .any(|input| text.contains(input.trim()))
    }
}

fn normalized_chunks(text: &str) -> Vec<String> {
    split_text_with_limits(
        &normalize_text_for_tts(text),
        true,
        STREAMING_CHUNK_LIMITS,
        &[],
    )
}

#[test]
fn a_streamed_read_goes_on_with_the_new_selection_without_a_gap() {
    let h = Harness::new(None);
    let read = h.start(FIRST);
    // Selected while the first text plays.
    h.selection.select(SECOND);
    h.join(read);

    let first = normalized_chunks(FIRST);
    let second = normalized_chunks(SECOND);
    let expected: Vec<String> = first.iter().chain(second.iter()).cloned().collect();
    assert_eq!(h.server.inputs(), expected, "both texts, in order");
    assert_eq!(
        h.device.gaps.load(Ordering::SeqCst),
        0,
        "no silence at the seam"
    );

    let events = h.host.events();
    assert!(!events.iter().any(|e| e.starts_with("error")), "{events:?}");
    let found = h
        .host
        .position("continuation: true")
        .expect("Up next shown");
    let started = h
        .host
        .position("continuation: false")
        .expect("Up next cleared");
    let second_text = h
        .host
        .position(&format!("text: {}", second[0]))
        .expect("the continuation's text shown");
    // The overlay switches to the continuation when its audio starts, and
    // the label goes away right then.
    assert!(found < started && started < second_text, "{events:?}");
    assert_eq!(events.last().map(String::as_str), Some("unload"));
    // Selected text read once: the end of the continuation saw it again.
    assert_eq!(
        events.iter().filter(|e| *e == "continuation: true").count(),
        1
    );
}

#[test]
fn a_stop_during_a_streamed_continuation_ends_the_read_and_queues_nothing_more() {
    let h = Harness::new(None);
    let long_second = SECOND.repeat(6);
    let read = h.start(FIRST);
    h.selection.select(&long_second);
    h.wait_for("the continuation to start streaming", || {
        h.host.position("continuation: true").is_some() && h.asked_for(&long_second)
    });
    // Slow the rest of the continuation down, then stop in the middle.
    h.server.piece_delay_ms.store(30, Ordering::SeqCst);
    h.stop();
    h.join(read);

    // The stopped player only drains: nothing is queued on it again, and
    // the server is asked for nothing more.
    let queued = h.device.player.len();
    let asked = h.server.inputs().len();
    for _ in 0..30 {
        assert!(
            h.device.player.len() <= queued,
            "audio queued after the stop"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        h.server.inputs().len(),
        asked,
        "no chunk asked for after the stop"
    );
    let events = h.host.events();
    assert!(!events.iter().any(|e| e.starts_with("error")), "{events:?}");
    assert!(!events.contains(&"unload".to_string()), "{events:?}");
}

#[test]
fn a_model_switch_during_a_streamed_continuation_ends_it() {
    let h = Harness::new(None);
    let long_second = SECOND.repeat(6);
    let read = h.start(FIRST);
    h.selection.select(&long_second);
    h.wait_for("the continuation to start streaming", || {
        h.host.position("continuation: true").is_some() && h.asked_for(&long_second)
    });
    // A switch stops the read, then replaces the engine.
    h.stop();
    h.slot.switch(|| true);
    h.join(read);

    let asked = h.server.inputs().len();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        h.server.inputs().len(),
        asked,
        "nothing asked of the old engine"
    );
    let events = h.host.events();
    assert!(!events.iter().any(|e| e.starts_with("error")), "{events:?}");
}

#[test]
fn an_unload_during_a_streamed_continuation_fails_the_read() {
    let h = Harness::new(None);
    let long_second = SECOND.repeat(6);
    h.server.piece_delay_ms.store(10, Ordering::SeqCst);
    let read = h.start(FIRST);
    h.selection.select(&long_second);
    h.wait_for("the continuation to start streaming", || {
        h.host.position("continuation: true").is_some() && h.asked_for(&long_second)
    });
    // Unloaded under the read (no stop first): its audio is refused.
    h.slot.invalidate();
    h.join(read);

    let events = h.host.events();
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("error: The speech model was unloaded or switched")),
        "{events:?}"
    );
    assert!(events.contains(&"hide".to_string()), "{events:?}");
}

#[test]
fn a_read_never_continues_into_another_selected_model() {
    let h = Harness::new(None);
    *h.host.model.lock().unwrap() = "kokoro".into();
    let read = h.start(FIRST);
    h.selection.select(SECOND);
    h.join(read);

    assert_eq!(h.server.inputs(), normalized_chunks(FIRST));
    let events = h.host.events();
    assert!(
        !events.iter().any(|e| e.starts_with("continuation")),
        "{events:?}"
    );
    assert_eq!(events.last().map(String::as_str), Some("unload"));
}

#[test]
fn a_continuation_uses_the_local_preprocessing_cache() {
    let dir = std::env::temp_dir().join(format!(
        "parrot-read-tests-cache-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let cache = Arc::new(PreprocessCache::new(dir.clone()));
    // The continuation's text was rewritten before (another read of it).
    let second = normalized_chunks(SECOND);
    let rewrites: Vec<String> = second
        .iter()
        .map(|chunk| chunk.replacen("Then", "And then", 1))
        .collect();
    for (chunk, rewrite) in second.iter().zip(&rewrites) {
        cache.put(&key(chunk), rewrite);
    }
    let preprocessor = Arc::new(CachingPreprocessor {
        cache: Arc::clone(&cache),
        asked: Mutex::default(),
    });
    let h = Harness::new(Some(preprocessor.clone()));
    let read = h.start(FIRST);
    h.selection.select(SECOND);
    h.join(read);

    let first = normalized_chunks(FIRST);
    // Only the first text went to the LLM; the continuation came from the
    // cache, and what the engine read is the stored rewrite.
    assert_eq!(*preprocessor.asked.lock().unwrap(), first);
    let inputs = h.server.inputs();
    assert_eq!(&inputs[first.len()..], rewrites.as_slice(), "{inputs:?}");
    // The first text's rewrites were stored for the next time.
    for chunk in &first {
        assert!(cache.get(&key(chunk)).is_some(), "{chunk}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

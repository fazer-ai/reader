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
    voicing: Arc<Mutex<Voicing>>,
}

/// How the fake server voices a text: how many samples, at what level.
#[derive(Default, Clone)]
struct Voicing {
    /// Texts voiced with [`TINY_SAMPLES`] only (less than a crossfade).
    tiny: Vec<String>,
    /// Every text voiced with [`TINY_SAMPLES`].
    all_tiny: bool,
    /// Texts voiced at a negative level (the rest are positive), so the
    /// history of each text can be told apart.
    negative: Vec<String>,
    /// Exact voicing of some texts: how many samples at what rate. A rate
    /// other than the PCM one is answered as a WAV.
    exact: Vec<(String, usize, u32)>,
}

/// Fewer samples than the crossfade holds back.
const TINY_SAMPLES: usize = 100;

impl Voicing {
    fn exact(&self, input: &str) -> Option<(usize, u32)> {
        self.exact
            .iter()
            .find(|(text, _, _)| text == input)
            .map(|(_, n, rate)| (*n, *rate))
    }

    fn samples(&self, input: &str) -> usize {
        if let Some((n, _)) = self.exact(input) {
            return n;
        }
        if self.all_tiny || self.tiny.iter().any(|t| t == input) {
            TINY_SAMPLES
        } else {
            input.chars().count() * SAMPLES_PER_CHAR
        }
    }

    fn level(&self, input: &str) -> i16 {
        if self.negative.iter().any(|t| t.contains(input.trim())) {
            -3000
        } else {
            3000
        }
    }
}

impl SpeechServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let inputs: Arc<Mutex<Vec<String>>> = Arc::default();
        let piece_delay_ms = Arc::new(AtomicU64::new(0));
        let voicing: Arc<Mutex<Voicing>> = Arc::default();
        {
            let inputs = Arc::clone(&inputs);
            let piece_delay_ms = Arc::clone(&piece_delay_ms);
            let voicing = Arc::clone(&voicing);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else {
                        return;
                    };
                    let inputs = Arc::clone(&inputs);
                    let delay = Duration::from_millis(piece_delay_ms.load(Ordering::SeqCst));
                    let voicing = voicing.lock().unwrap().clone();
                    thread::spawn(move || serve_speech(stream, &inputs, delay, &voicing));
                }
            });
        }
        Self {
            url,
            inputs,
            piece_delay_ms,
            voicing,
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

fn serve_speech(
    mut stream: TcpStream,
    inputs: &Mutex<Vec<String>>,
    delay: Duration,
    voicing: &Voicing,
) {
    let request = read_request(&mut stream);
    let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
    let json = serde_json::from_str::<serde_json::Value>(body).unwrap_or_default();
    let input = json["input"].as_str().unwrap_or_default().to_string();
    let wants_wav = json["response_format"] == "wav";
    let samples = voicing.samples(&input);
    let level = voicing.level(&input);
    // A rate other than the PCM one comes as a WAV, and so does anything
    // once the engine asks for WAV (after a WAV answer to a PCM request).
    let wav_rate = match voicing.exact(&input) {
        Some((_, rate)) if rate != 24_000 || wants_wav => Some(rate),
        None if wants_wav => Some(24_000),
        _ => None,
    };
    if let Some(rate) = wav_rate {
        let mut wav = std::io::Cursor::new(Vec::new());
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::new(&mut wav, spec).unwrap();
            for _ in 0..samples {
                writer.write_sample(level).unwrap();
            }
            writer.finalize().unwrap();
        }
        let body = wav.into_inner();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n",
            body.len()
        );
        let _ = stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.write_all(&body));
        return;
    }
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
        let piece: Vec<u8> = (0..n).flat_map(|_| level.to_le_bytes()).collect();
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
struct FakeSelection(Mutex<Option<String>>, AtomicUsize);

impl FakeSelection {
    fn select(&self, text: &str) {
        *self.0.lock().unwrap() = Some(text.to_string());
    }

    /// How many times the selection was looked at.
    fn lookups(&self) -> usize {
        self.1.load(Ordering::SeqCst)
    }
}

impl SelectionSource for FakeSelection {
    fn clean_selection(&self) -> continuation::SelectionRead {
        self.1.fetch_add(1, Ordering::SeqCst);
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
    history: Option<Arc<RecordingHistory>>,
    /// Texts split into these chunks instead of the read's splitter.
    chunking: Mutex<Vec<(String, Vec<String>)>>,
    /// Runs once every chunk of a text was synthesized, with its number.
    on_segment_synthesized: Mutex<Option<SegmentHook>>,
}

type SegmentHook = Box<dyn Fn(usize) + Send>;

impl FakeHost {
    fn new(preprocessor: Option<Arc<dyn TextPreprocessor>>) -> Self {
        Self {
            events: Mutex::default(),
            continue_on: AtomicBool::new(true),
            model: Mutex::new("remote".into()),
            preprocessor,
            history: None,
            chunking: Mutex::default(),
            on_segment_synthesized: Mutex::default(),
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
        reading: &Reading,
    ) -> (Arc<Vec<String>>, ChunkSource) {
        let given = self
            .chunking
            .lock()
            .unwrap()
            .iter()
            .find(|(text, _)| text == normalized)
            .map(|(_, chunks)| chunks.clone());
        if let Some(chunks) = given {
            let chunks = Arc::new(chunks);
            let source = ChunkSource::new(
                Arc::clone(&chunks),
                None,
                Arc::new(TextRules::new(request_id, Vec::new())),
                cancel.clone(),
            );
            return (chunks, source);
        }
        segment_source(
            TextRules::new(request_id, Vec::new()).reading(reading.languages, reading.normalize),
            normalized,
            shorten_first_chunk,
            limits,
            cancel,
            |_| self.preprocessor.clone(),
        )
    }

    fn history(&self) -> Option<Arc<dyn HistoryStore>> {
        self.history.clone().map(|h| h as Arc<dyn HistoryStore>)
    }

    fn unload_after(&self, _request_id: u64) {
        self.push("unload".into());
    }

    fn segment_synthesized(&self, segment: usize) {
        if let Some(hook) = self.on_segment_synthesized.lock().unwrap().as_ref() {
            hook(segment);
        }
    }
}

/// A history in a temp dir that keeps each saved entry's text and samples.
struct RecordingHistory {
    dir: std::path::PathBuf,
    saved: Mutex<Vec<(String, Vec<f32>)>>,
}

impl RecordingHistory {
    fn new() -> Arc<Self> {
        // Unique per history: reads run in parallel.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "reader-read-tests-history-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Arc::new(Self {
            dir,
            saved: Mutex::default(),
        })
    }
}

impl Drop for RecordingHistory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl HistoryStore for RecordingHistory {
    fn begin(&self, sample_rate: u32) -> anyhow::Result<HistorySpool> {
        HistorySpool::create(&self.dir, sample_rate, None)
    }

    fn save(&self, spool: HistorySpool, text: String) -> anyhow::Result<()> {
        let (path, _) = spool.finish()?;
        let samples = hound::WavReader::open(&path)?
            .samples::<i16>()
            .map(|s| f32::from(s.unwrap()) / 32768.0)
            .collect();
        self.saved.lock().unwrap().push((text, samples));
        Ok(())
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
    fn with_history(history: Arc<RecordingHistory>) -> Self {
        let mut h = Self::new(None);
        let mut host = FakeHost::new(None);
        host.history = Some(history);
        h.host = Arc::new(host);
        h
    }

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
            &remote_reading(),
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
            style_index: estimate_kokoro_style_index(&chunks),
            shorten_first_chunk: true,
            reading: remote_reading(),
            companion: Default::default(),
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

/// A read by the remote test engine (voice "alloy"), in English only and
/// without normalization.
fn remote_reading() -> Reading {
    let choice = crate::settings::LanguageChoice {
        languages: crate::language::ReadLanguages::only(crate::language::Lang::EnUs),
        primary_voice: None,
        secondary_voice: None,
    };
    Reading::resolve(
        &choice,
        false,
        Some(&EngineType::OpenAiCompatible),
        &["alloy".to_string()],
        None,
    )
}

fn normalized_chunks(text: &str) -> Vec<String> {
    split_text_with_limits(
        &normalize_text_for_tts(text),
        true,
        STREAMING_CHUNK_LIMITS,
        &[],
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
        "reader-read-tests-cache-{}-{}",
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

/// Reads `text` and waits for it to end, with continuing on or off. The
/// read must end (it never waits forever on a chunk held back whole).
fn read_to_the_end(h: &Harness, text: &str, continue_on: bool, then: Option<&str>) {
    h.host.continue_on.store(continue_on, Ordering::SeqCst);
    let read = h.start(text);
    if let Some(next) = then {
        h.selection.select(next);
    }
    h.join(read);
    let events = h.host.events();
    assert!(!events.iter().any(|e| e.starts_with("error")), "{events:?}");
    assert_eq!(
        events.last().map(String::as_str),
        Some("unload"),
        "{events:?}"
    );
}

#[test]
fn a_read_of_only_chunks_shorter_than_the_crossfade_ends() {
    for continue_on in [false, true] {
        let h = Harness::new(None);
        h.server.voicing.lock().unwrap().all_tiny = true;
        read_to_the_end(&h, FIRST, continue_on, None);
        assert_eq!(h.server.inputs(), normalized_chunks(FIRST));
    }
}

#[test]
fn a_read_whose_last_chunk_is_shorter_than_the_crossfade_ends() {
    for continue_on in [false, true] {
        let h = Harness::new(None);
        let last = normalized_chunks(FIRST).last().unwrap().clone();
        h.server.voicing.lock().unwrap().tiny.push(last);
        read_to_the_end(&h, FIRST, continue_on, None);
    }
}

#[test]
fn a_continuation_after_a_last_chunk_shorter_than_the_crossfade() {
    let h = Harness::new(None);
    let last = normalized_chunks(FIRST).last().unwrap().clone();
    h.server.voicing.lock().unwrap().tiny.push(last);
    read_to_the_end(&h, FIRST, true, Some(SECOND));
    let expected: Vec<String> = normalized_chunks(FIRST)
        .into_iter()
        .chain(normalized_chunks(SECOND))
        .collect();
    assert_eq!(h.server.inputs(), expected);
}

#[test]
fn each_text_of_a_continued_read_keeps_its_own_audio_in_the_history() {
    let history = RecordingHistory::new();
    let h = Harness::with_history(Arc::clone(&history));
    // The first text is voiced positive, the continuation negative.
    h.server
        .voicing
        .lock()
        .unwrap()
        .negative
        .push(SECOND.to_string());
    read_to_the_end(&h, FIRST, true, Some(SECOND));

    let started = Instant::now();
    while history.saved.lock().unwrap().len() < 2 && started.elapsed() < TIMEOUT {
        thread::sleep(Duration::from_millis(5));
    }
    let saved = history.saved.lock().unwrap().clone();
    assert_eq!(saved.len(), 2, "one entry per text");
    let (first_text, first) = &saved[0];
    let (second_text, second) = &saved[1];
    assert_eq!(first_text, FIRST);
    assert_eq!(second_text, SECOND);
    let first_len: usize = normalized_chunks(FIRST)
        .iter()
        .map(|c| c.chars().count() * SAMPLES_PER_CHAR)
        .sum();
    let second_len: usize = normalized_chunks(SECOND)
        .iter()
        .map(|c| c.chars().count() * SAMPLES_PER_CHAR)
        .sum();
    // All of each text's audio, and nothing of the other's: no tail left
    // behind, no blend across the seam.
    assert!(
        first.iter().all(|s| *s > 0.0),
        "the first entry has audio of the second"
    );
    assert!(
        second.iter().all(|s| *s < 0.0),
        "the second entry has audio of the first"
    );
    // Crossfades inside a text overlap its chunks' audio.
    let crossfaded = |len: usize, chunks: usize| len - (chunks - 1) * CROSSFADE_SAMPLES;
    assert_eq!(
        first.len(),
        crossfaded(first_len, normalized_chunks(FIRST).len())
    );
    assert_eq!(
        second.len(),
        crossfaded(second_len, normalized_chunks(SECOND).len())
    );
}

/// A chunk of the reads below: its text, how many samples the engine
/// returns for it and at what rate.
type ChunkSpec = (usize, u32);

/// What the history of each text must hold: the text's chunks as the
/// read brings them to its rate (the first chunk's) and joins them, from a
/// fresh joiner per text. `level` is each text's sample value.
fn expected_history(texts: &[(Vec<ChunkSpec>, f32)]) -> Vec<Vec<f32>> {
    use crate::managers::resample::SincResampler;
    let read_rate = texts
        .iter()
        .flat_map(|(chunks, _)| chunks.iter())
        .find(|(n, _)| *n > 0)
        .map(|(_, rate)| *rate);
    texts
        .iter()
        .map(|(chunks, level)| {
            let mut joiner = ChunkJoiner::default();
            let mut out = Vec::new();
            for (n, rate) in chunks {
                joiner.begin_chunk();
                if *n == 0 {
                    continue;
                }
                let read_rate = read_rate.unwrap();
                let input = vec![*level; *n];
                let frames = if *rate == read_rate {
                    input
                } else {
                    let mut resampler = SincResampler::new(*rate, read_rate);
                    let mut frames = Vec::new();
                    resampler.push(&input, &mut |f| frames.extend_from_slice(f));
                    resampler.finish(&mut |f| frames.extend_from_slice(f));
                    frames
                };
                out.extend(joiner.push(&frames));
                out.extend(joiner.finish_chunk());
            }
            out.extend(joiner.flush());
            out
        })
        .collect()
}

/// Runs one read of `texts` (the first read, the rest continuations
/// selected while it plays) and checks that it ends and that each text's
/// history entry holds exactly that text's audio. Returns a description of
/// what went wrong.
fn run_chunk_case(texts: &[Vec<ChunkSpec>], continue_on: bool) -> Result<(), String> {
    let history = RecordingHistory::new();
    let h = Harness::with_history(Arc::clone(&history));
    h.host.continue_on.store(continue_on, Ordering::SeqCst);
    let names = ["Alpha", "Beta", "Gamma"];
    let words = ["one", "two", "three", "four"];
    let mut specs: Vec<(Vec<ChunkSpec>, f32)> = Vec::new();
    let mut full_texts = Vec::new();
    for (t, chunks) in texts.iter().enumerate() {
        let chunk_texts: Vec<String> = (0..chunks.len())
            .map(|c| format!("{} {}.", names[t], words[c]))
            .collect();
        let text = chunk_texts.join(" ");
        let level = if t % 2 == 0 { 3000 } else { -3000 };
        {
            let mut voicing = h.server.voicing.lock().unwrap();
            for (chunk, (n, rate)) in chunk_texts.iter().zip(chunks) {
                voicing.exact.push((chunk.clone(), *n, *rate));
                if level < 0 {
                    voicing.negative.push(chunk.clone());
                }
            }
        }
        h.host
            .chunking
            .lock()
            .unwrap()
            .push((normalize_text_for_tts(&text), chunk_texts));
        specs.push((chunks.clone(), f32::from(level as i16) / 32768.0));
        full_texts.push(text);
    }
    // Only the first continuation is selected: the one after it would need
    // a new selection while the second text plays.
    if continue_on && full_texts.len() > 1 {
        h.selection.select(&full_texts[1]);
    }
    let read = h.start(&full_texts[0]);
    let started = Instant::now();
    while !read.is_finished() {
        if started.elapsed() > TIMEOUT {
            return Err(format!(
                "the read never ended; events: {:?}",
                h.host.events()
            ));
        }
        thread::sleep(Duration::from_millis(5));
    }
    read.join().map_err(|_| "the read panicked".to_string())?;

    let read_texts = if continue_on { texts.len().min(2) } else { 1 };
    let expected = expected_history(&specs[..read_texts]);
    let events = h.host.events();
    if expected[0].is_empty() {
        // Nothing to play at all: the read ends with an error.
        return if events.iter().any(|e| e.starts_with("error")) {
            Ok(())
        } else {
            Err(format!("an empty read ended without an error: {events:?}"))
        };
    }
    if events.iter().any(|e| e.starts_with("error")) {
        return Err(format!("errors: {events:?}"));
    }
    if read_texts == 2 {
        // A continuation that brought nothing to play: its "Up next" goes
        // and the selection is not looked at again. One that plays is
        // looked past once more, at its end.
        let continued_empty = expected[1].is_empty();
        let want_lookups = if continued_empty { 1 } else { 2 };
        if h.selection.lookups() != want_lookups {
            return Err(format!(
                "{} selection lookups, expected {want_lookups}; events: {events:?}",
                h.selection.lookups()
            ));
        }
        let up_next = events.iter().rposition(|e| e == "continuation: true");
        let cleared = events.iter().rposition(|e| e == "continuation: false");
        if continued_empty && !matches!((up_next, cleared), (Some(u), Some(c)) if c > u) {
            return Err(format!("\"Up next\" left up: {events:?}"));
        }
    }
    let wanted: Vec<(String, Vec<f32>)> = full_texts
        .iter()
        .zip(expected)
        .filter(|(_, audio)| !audio.is_empty())
        .map(|(text, audio)| (text.clone(), audio))
        .collect();
    let deadline = Instant::now() + Duration::from_secs(5);
    while history.saved.lock().unwrap().len() < wanted.len() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    let saved = history.saved.lock().unwrap().clone();
    if saved.len() != wanted.len() {
        return Err(format!(
            "{} history entries, expected {}",
            saved.len(),
            wanted.len()
        ));
    }
    for ((text, audio), (want_text, want)) in saved.iter().zip(&wanted) {
        if text != want_text {
            return Err(format!("entry for {text:?}, expected {want_text:?}"));
        }
        if audio.len() != want.len() {
            return Err(format!(
                "{text:?}: {} samples in history, expected {}",
                audio.len(),
                want.len()
            ));
        }
        if let Some(i) = (0..want.len()).find(|&i| (audio[i] - want[i]).abs() > 1e-3) {
            return Err(format!(
                "{text:?}: sample {i} is {}, expected {}",
                audio[i], want[i]
            ));
        }
    }
    Ok(())
}

#[test]
fn every_read_ends_and_keeps_each_texts_audio_whatever_its_chunks() {
    // Chunk sizes: none, one sample, less than the crossfade, normal.
    // Rates: the PCM one and others the read resamples (one sample at
    // 96 kHz resamples to none at 24 kHz).
    const SIZES: [usize; 4] = [0, 1, 100, 2400];
    const RATES: [u32; 3] = [24_000, 96_000, 16_000];
    let mut cases: Vec<(Vec<Vec<ChunkSpec>>, bool)> = vec![
        // The cases found by review: a short text, then a continuation
        // whose only chunk resamples to nothing.
        (vec![vec![(100, 24_000)], vec![(1, 96_000)]], true),
        (vec![vec![(2400, 24_000), (1, 96_000)]], false),
        (vec![vec![(2400, 24_000), (1, 96_000)]], true),
        (vec![vec![(0, 24_000)], vec![(2400, 24_000)]], true),
        // A last chunk shorter than the crossfade, whose start blends into
        // the end of the previous chunk's tail.
        (
            vec![vec![(2400, 24_000), (100, 24_000)], vec![(2400, 24_000)]],
            true,
        ),
        // Continuations with nothing to play: no audio, or audio that
        // resamples to nothing.
        (vec![vec![(2400, 24_000)], vec![(0, 24_000)]], true),
        (
            vec![vec![(2400, 24_000)], vec![(1, 96_000), (0, 16_000)]],
            true,
        ),
    ];
    // A fixed pseudo-random sweep over sequences of chunks.
    let mut seed: u64 = 0x5eed;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((seed >> 33) as usize) % n
    };
    for _ in 0..36 {
        let texts = 1 + next(2);
        let case: Vec<Vec<ChunkSpec>> = (0..texts)
            .map(|_| {
                (0..1 + next(3))
                    .map(|_| (SIZES[next(SIZES.len())], RATES[next(RATES.len())]))
                    .collect()
            })
            .collect();
        let continue_on = texts > 1 && next(2) == 0;
        cases.push((case, continue_on));
    }
    let failures: Vec<String> = cases
        .into_iter()
        .map(|(case, continue_on)| {
            thread::spawn(move || {
                run_chunk_case(&case, continue_on)
                    .map_err(|e| format!("{case:?} (continue: {continue_on}): {e}"))
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .filter_map(|t| t.join().unwrap().err())
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn up_next_goes_away_only_when_its_own_continuation_starts() {
    let host = FakeHost::new(None);
    let requests = Arc::new(RequestState::new());
    let up_next = UpNext::new(ReadOwner {
        request_id: requests.begin(),
        requests: Arc::clone(&requests),
    });
    // B is found, then starts.
    up_next.announce(1, &host);
    up_next.started(1, &host);
    // C is found while the overlay has not caught up with B yet; its late
    // update about B leaves C's label alone.
    up_next.announce(2, &host);
    up_next.started(1, &host);
    up_next.started(0, &host);
    assert_eq!(
        host.events(),
        [
            "continuation: true",
            "continuation: false",
            "continuation: true"
        ]
    );
    // C starts.
    up_next.started(2, &host);
    assert_eq!(
        host.events().last().map(String::as_str),
        Some("continuation: false")
    );
    assert_eq!(host.events().len(), 4);
    // Once a newer read owns the request, this one emits nothing.
    up_next.announce(3, &host);
    requests.stop(|_| {});
    requests.begin();
    up_next.started(3, &host);
    up_next.announce(4, &host);
    assert_eq!(host.events().len(), 5, "{:?}", host.events());
}

#[test]
fn a_read_stopped_after_an_empty_continuation_leaves_a_newer_reads_overlay_alone() {
    let h = Arc::new(Harness::new(None));
    let first = normalize_text_for_tts(FIRST);
    let second = normalize_text_for_tts(SECOND);
    h.host.chunking.lock().unwrap().extend([
        (first.clone(), vec![first.clone()]),
        (second.clone(), vec![second.clone()]),
    ]);
    // The continuation's audio resamples to no sample at all.
    h.server
        .voicing
        .lock()
        .unwrap()
        .exact
        .push((second.clone(), 1, 96_000));
    // Between the continuation's synthesis and the read's cleanup of it,
    // the read is stopped and a newer one takes the request.
    {
        let requests = Arc::clone(&h.requests);
        let read_cancel = Arc::clone(&h.read_cancel);
        let lifecycle = Arc::clone(&h.lifecycle);
        let current_sink = Arc::clone(&h.current_sink);
        let host = Arc::downgrade(&h.host);
        *h.host.on_segment_synthesized.lock().unwrap() = Some(Box::new(move |segment| {
            if segment != 1 {
                return;
            }
            requests.stop(|_| {
                if let Some((_, token)) = read_cancel.lock().unwrap().take() {
                    token.cancel();
                }
                lifecycle.store(TtsLifecycleState::Idle as u8, Ordering::SeqCst);
                if let Some(active) = current_sink.lock().unwrap().take() {
                    active.sink.stop();
                }
            });
            requests.begin();
            if let Some(host) = host.upgrade() {
                host.push("newer read".into());
            }
        }));
    }
    let read = h.start(FIRST);
    h.selection.select(SECOND);
    h.join(read);

    let events = h.host.events();
    let newer = h
        .host
        .position("newer read")
        .unwrap_or_else(|| panic!("the newer read started; events: {events:?}"));
    let late: Vec<&String> = events[newer + 1..]
        .iter()
        .filter(|e| *e != "unload")
        .collect();
    assert!(
        late.is_empty(),
        "the stopped read touched the newer read's overlay: {late:?}; events: {events:?}"
    );
}

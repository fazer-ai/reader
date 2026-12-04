//! The voices macOS ships and downloads (Ajustes do Sistema >
//! Acessibilidade > Conteúdo Falado), read through `AVSpeechSynthesizer`.
//! Nothing to download: the model is listed on macOS only, and its voices
//! are the ones installed on the Mac.
//!
//! A voice id carries what the app needs without asking the system again:
//! `apple:<lang>:<quality>:<identifier>:<name>`, such as
//! `apple:pt-BR:enhanced:com.apple.voice.enhanced.pt-BR.Luciana:Luciana`.
//! The language places the voice in the read languages, the quality orders
//! and labels it, and the identifier picks it (the name can change with the
//! system language, the identifier does not).
//!
//! `AVSpeechSynthesizer` hands its audio to the main queue, so a synthesis
//! waits on the main run loop: the app's event loop runs it. A synthesis
//! never runs on the main thread itself, which would wait on itself.

use super::{HfRepo, LoadContext, ModelFamily, SpeechEngine};
use crate::language::Lang;
use crate::managers::model::{EngineType, ModelInfo};

/// Id (and directory name) of the Mac voices model.
pub const MODEL_ID: &str = "apple-voices";

/// Prefix of every Mac voice id.
const PREFIX: &str = "apple:";

/// How good a Mac voice sounds, as the system grades it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Quality {
    Default,
    Enhanced,
    Premium,
}

impl Quality {
    fn tag(self) -> &'static str {
        match self {
            Quality::Default => "default",
            Quality::Enhanced => "enhanced",
            Quality::Premium => "premium",
        }
    }

    fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "default" => Some(Quality::Default),
            "enhanced" => Some(Quality::Enhanced),
            "premium" => Some(Quality::Premium),
            _ => None,
        }
    }

    /// `AVSpeechSynthesisVoiceQuality` (1 default, 2 enhanced, 3 premium).
    pub fn from_raw(raw: isize) -> Self {
        match raw {
            3 => Quality::Premium,
            2 => Quality::Enhanced,
            _ => Quality::Default,
        }
    }
}

/// A Mac voice as the system describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemVoice {
    pub identifier: String,
    pub name: String,
    /// BCP-47 locale, such as `pt-BR`.
    pub locale: String,
    pub quality: Quality,
    /// A novelty voice (Bells, Zarvox) or the person's own Personal Voice.
    pub special: bool,
}

/// A Mac voice the app reads with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppleVoice {
    pub lang: Lang,
    pub quality: Quality,
    pub identifier: String,
    pub name: String,
}

impl AppleVoice {
    /// The voice id the settings and the voice lists carry.
    pub fn id(&self) -> String {
        format!(
            "{PREFIX}{}:{}:{}:{}",
            self.lang.tag(),
            self.quality.tag(),
            self.identifier,
            self.name
        )
    }

    pub fn parse(id: &str) -> Option<Self> {
        let rest = id.strip_prefix(PREFIX)?;
        let mut parts = rest.splitn(4, ':');
        let lang = Lang::from_tag(parts.next()?)?;
        let quality = Quality::from_tag(parts.next()?)?;
        let identifier = parts.next().filter(|s| !s.is_empty())?.to_string();
        let name = parts.next().unwrap_or_default().to_string();
        Some(Self {
            lang,
            quality,
            identifier,
            name,
        })
    }
}

/// The language of a Mac voice id, `None` for any other voice.
pub fn lang_of_voice(voice: &str) -> Option<Lang> {
    AppleVoice::parse(voice).map(|v| v.lang)
}

/// What identifies a voice across system languages: the identifier of a
/// Mac voice, the id itself of any other.
pub fn voice_key(voice: &str) -> &str {
    match voice.strip_prefix(PREFIX) {
        Some(rest) => rest.split(':').nth(2).unwrap_or(voice),
        None => voice,
    }
}

/// The read language of a Mac voice's locale, when the app reads it with
/// that accent: Portuguese only from Brazil, English from the United States
/// or Britain, Chinese only in Mandarin. Other regions of a language the
/// app reads (Spanish from Mexico, French from Canada) read it as well.
pub fn lang_of_locale(locale: &str) -> Option<Lang> {
    let locale = locale.trim().replace('_', "-");
    let mut parts = locale.split('-');
    let base = parts.next()?.to_ascii_lowercase();
    let region = parts.next().map(|r| r.to_ascii_uppercase());
    match (base.as_str(), region.as_deref()) {
        ("pt", Some("BR")) => Some(Lang::PtBr),
        ("en", Some("US")) => Some(Lang::EnUs),
        ("en", Some("GB")) => Some(Lang::EnGb),
        ("zh", Some("CN" | "TW")) => Some(Lang::Zh),
        ("pt" | "en" | "zh", _) => None,
        ("es" | "fr" | "it" | "ja" | "hi", _) => Lang::from_tag(&base),
        _ => None,
    }
}

/// Whether the app offers a system voice: the current voices
/// (`com.apple.voice.*`) and the Siri voices the system lends to apps, in a
/// language the app reads, never a novelty voice, the person's own voice,
/// a "super compact" copy of a voice listed in full, or the older robotic
/// families (Eloquence, the MacinTalk voices).
fn offered(voice: &SystemVoice) -> Option<Lang> {
    if voice.special {
        return None;
    }
    let id = voice.identifier.as_str();
    let current = id.starts_with("com.apple.voice.") || id.starts_with("com.apple.siri.");
    if !current || id.contains(".super-compact.") {
        return None;
    }
    lang_of_locale(&voice.locale)
}

/// The Mac voices the app offers among `system`, best first: by language
/// in [`Lang::ALL`] order, then by quality, then by name. A Siri voice is
/// named after Siri, since the system calls it just "Voice 2".
pub fn offered_voices(system: &[SystemVoice]) -> Vec<AppleVoice> {
    let mut voices: Vec<AppleVoice> = system
        .iter()
        .filter_map(|voice| {
            let lang = offered(voice)?;
            let name = if voice.identifier.starts_with("com.apple.siri.") {
                format!("Siri {}", voice.name)
            } else {
                voice.name.clone()
            };
            Some(AppleVoice {
                lang,
                quality: voice.quality,
                identifier: voice.identifier.clone(),
                name: name.replace(':', " "),
            })
        })
        .collect();
    let order = |lang: Lang| Lang::ALL.iter().position(|l| *l == lang);
    voices.sort_by(|a, b| {
        order(a.lang)
            .cmp(&order(b.lang))
            .then_with(|| b.quality.cmp(&a.quality))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.identifier.cmp(&b.identifier))
    });
    voices.dedup_by(|a, b| a.identifier == b.identifier);
    voices
}

/// The best voice of `lang` among `voices`, the first one otherwise.
pub fn best_voice_for(voices: &[AppleVoice], lang: Lang) -> Option<&AppleVoice> {
    voices.iter().find(|v| v.lang == lang)
}

/// The rates below this one sound the same as it, or, for the Siri voices,
/// as the normal rate: the slowest a Mac voice reads, about 0.8x.
const SLOWEST_RATE: f32 = 0.3;

/// `AVSpeechUtterance.rate` for the app's speed (1.0 is normal). The rate
/// is not linear: measured on Luciana and on a Siri voice, the speed for a
/// rate, between these points, is close to a straight line.
pub fn rate_for_speed(speed: f32) -> f32 {
    // (speed, rate), measured on 03/12/2026 (macOS 27).
    const POINTS: [(f32, f32); 8] = [
        (0.82, 0.3),
        (1.0, 0.5),
        (1.3, 0.55),
        (1.6, 0.6),
        (1.86, 0.65),
        (2.15, 0.7),
        (2.8, 0.8),
        (3.4, 0.9),
    ];
    if !speed.is_finite() {
        return 0.5;
    }
    if speed <= POINTS[0].0 {
        return SLOWEST_RATE;
    }
    for pair in POINTS.windows(2) {
        let ((s0, r0), (s1, r1)) = (pair[0], pair[1]);
        if speed <= s1 {
            return r0 + (speed - s0) / (s1 - s0) * (r1 - r0);
        }
    }
    POINTS[POINTS.len() - 1].1
}

/// The Mac voices model, as listed on macOS.
pub fn model_entry() -> ModelInfo {
    ModelInfo {
        id: MODEL_ID.to_string(),
        name: "Mac voices".to_string(),
        description: "The voices installed on this Mac, no download".to_string(),
        filename: MODEL_ID.to_string(),
        url: None,
        size_mb: 0,
        is_downloaded: true,
        is_downloading: false,
        partial_size: 0,
        is_directory: false,
        engine_type: EngineType::AppleSystem,
        accuracy_score: 0.0,
        speed_score: 0.0,
        is_recommended: false,
        supported_languages: installed_languages(),
        is_custom: false,
        components: Vec::new(),
    }
}

/// The Mac voices installed now, best first, as the engine lists them.
/// `None` off macOS.
pub fn installed_voice_ids() -> Option<Vec<String>> {
    #[cfg(target_os = "macos")]
    {
        Some(
            offered_voices(&macos::system_voices())
                .iter()
                .map(AppleVoice::id)
                .collect(),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The model card's language tag of a read language, as the other models
/// write them (see `managers::model::kokoro_languages`).
fn card_tag(lang: Lang) -> &'static str {
    match lang {
        Lang::EnUs => "en",
        Lang::EnGb => "en-gb",
        Lang::Es => "es",
        Lang::Fr => "fr",
        Lang::Hi => "hi",
        Lang::It => "it",
        Lang::Ja => "ja",
        Lang::PtBr => "pt",
        Lang::Zh => "zh-Hans",
    }
}

/// The languages of `voices`, as the model card lists them, in
/// [`Lang::ALL`] order.
pub fn languages_of(voices: &[AppleVoice]) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for voice in voices {
        let tag = card_tag(voice.lang).to_string();
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// The languages the Mac has a voice for now: what the model card offers,
/// so the Models filter agrees with what reads.
pub fn installed_languages() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        languages_of(&offered_voices(&macos::system_voices()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Whether this build lists the Mac voices.
pub fn offered_here() -> bool {
    cfg!(target_os = "macos")
}

pub struct AppleSystem;

impl ModelFamily for AppleSystem {
    fn engine_type(&self) -> EngineType {
        EngineType::AppleSystem
    }

    fn layout(&self) -> &'static str {
        "the voices installed on a Mac"
    }

    fn detect(&self, _repo: &HfRepo) -> Vec<ModelInfo> {
        Vec::new()
    }

    #[cfg(target_os = "macos")]
    fn load(&self, _ctx: &LoadContext) -> Result<Box<dyn SpeechEngine>, String> {
        Ok(Box::new(macos::AppleEngine::new()))
    }

    #[cfg(not(target_os = "macos"))]
    fn load(&self, _ctx: &LoadContext) -> Result<Box<dyn SpeechEngine>, String> {
        Err("the Mac voices exist only on macOS".into())
    }
}

#[cfg(target_os = "macos")]
pub mod macos {
    use std::ptr::NonNull;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::NSObjectProtocol;
    use objc2::sel;
    use objc2_avf_audio::{
        AVAudioBuffer, AVAudioPCMBuffer, AVSpeechBoundary, AVSpeechSynthesisVoice,
        AVSpeechSynthesisVoiceTraits, AVSpeechSynthesizer, AVSpeechUtterance,
    };
    use objc2_foundation::NSString;
    use tts_rs::SynthesisResult;

    use super::{best_voice_for, offered_voices, rate_for_speed, AppleVoice, Quality, SystemVoice};
    use crate::model_families::openai_compatible::AudioSink;
    use crate::model_families::{SpeechEngine, StreamControl};

    /// Longest wait for the next piece of audio. The first one comes in
    /// well under a second; nothing for this long means the main run loop
    /// is not running (or the voice is gone).
    const STALL: Duration = Duration::from_secs(20);

    /// The voices installed on this Mac.
    pub fn system_voices() -> Vec<SystemVoice> {
        // SAFETY: class methods and getters of AVFoundation, called with
        // valid objects.
        unsafe {
            AVSpeechSynthesisVoice::speechVoices()
                .iter()
                .map(|voice| {
                    // voiceTraits came with macOS 14. On 13 the novelty voices
                    // are the MacinTalk ones, which `offered` leaves out by
                    // identifier, and Personal Voice does not exist.
                    let traits = if voice.respondsToSelector(sel!(voiceTraits)) {
                        voice.voiceTraits()
                    } else {
                        AVSpeechSynthesisVoiceTraits::None
                    };
                    SystemVoice {
                        identifier: voice.identifier().to_string(),
                        name: voice.name().to_string(),
                        locale: voice.language().to_string(),
                        quality: Quality::from_raw(voice.quality().0),
                        special: traits.contains(AVSpeechSynthesisVoiceTraits::IsNoveltyVoice)
                            || traits.contains(AVSpeechSynthesisVoiceTraits::IsPersonalVoice),
                    }
                })
                .collect()
        }
    }

    enum Piece {
        Audio(Vec<f32>, u32),
        Done,
    }

    /// Mono samples of a buffer: channel 0 of float or 16-bit audio.
    fn samples_of(buffer: &AVAudioBuffer) -> Option<(Vec<f32>, u32)> {
        let pcm: &AVAudioPCMBuffer = buffer.downcast_ref()?;
        // SAFETY: the buffer is valid for the callback, and its channel
        // data holds `frameLength` frames, `stride` apart.
        unsafe {
            let frames = pcm.frameLength() as usize;
            let rate = pcm.format().sampleRate().round() as u32;
            let stride = pcm.stride().max(1);
            let float = pcm.floatChannelData();
            if !float.is_null() {
                let channel = (*float).as_ptr();
                return Some((
                    (0..frames).map(|i| *channel.add(i * stride)).collect(),
                    rate,
                ));
            }
            let int16 = pcm.int16ChannelData();
            if !int16.is_null() {
                let channel = (*int16).as_ptr();
                return Some((
                    (0..frames)
                        .map(|i| f32::from(*channel.add(i * stride)) / 32768.0)
                        .collect(),
                    rate,
                ));
            }
            Some((Vec::new(), rate))
        }
    }

    /// Reads `text` with the voice `identifier`, handing each piece of
    /// audio to `on_audio` on this thread as the system makes it.
    pub fn speak(
        text: &str,
        identifier: &str,
        speed: f32,
        on_audio: &mut AudioSink<'_>,
        control: &StreamControl<'_>,
    ) -> Result<(), String> {
        if objc2::MainThreadMarker::new().is_some() {
            return Err("the Mac voices do not read on the main thread".into());
        }
        let (tx, rx) = mpsc::channel::<Piece>();
        // SAFETY: AVFoundation objects made and used here, with a block
        // that lives until the synthesizer releases it.
        let synthesizer = unsafe {
            let voice =
                AVSpeechSynthesisVoice::voiceWithIdentifier(&NSString::from_str(identifier))
                    .ok_or_else(|| format!("the Mac voice {identifier} is not installed"))?;
            let utterance = AVSpeechUtterance::speechUtteranceWithString(&NSString::from_str(text));
            utterance.setVoice(Some(&voice));
            utterance.setRate(rate_for_speed(speed));
            let synthesizer: Retained<AVSpeechSynthesizer> = AVSpeechSynthesizer::new();
            let block = RcBlock::new(move |buffer: NonNull<AVAudioBuffer>| {
                let piece = match samples_of(buffer.as_ref()) {
                    Some((samples, _)) if samples.is_empty() => Piece::Done,
                    Some((samples, rate)) => Piece::Audio(samples, rate),
                    None => return,
                };
                let _ = tx.send(piece);
            });
            synthesizer.writeUtterance_toBufferCallback(&utterance, RcBlock::as_ptr(&block));
            synthesizer
        };
        let stop = || {
            // SAFETY: stopping a synthesizer this thread made.
            unsafe {
                synthesizer.stopSpeakingAtBoundary(AVSpeechBoundary::Immediate);
            }
        };
        let mut last = Instant::now();
        loop {
            if !(control.keep_going)() {
                stop();
                return Ok(());
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Piece::Audio(samples, rate)) => {
                    while !(control.has_room)() {
                        if !(control.keep_going)() {
                            stop();
                            return Ok(());
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    on_audio(samples, rate);
                    last = Instant::now();
                }
                Ok(Piece::Done) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) if last.elapsed() < STALL => {}
                Err(_) => {
                    stop();
                    return Err("the Mac voice stopped answering".into());
                }
            }
        }
    }

    /// What a read with a Mac voice gave (see [`probe`]).
    pub struct Probe {
        pub voice: String,
        pub samples: Vec<f32>,
        pub sample_rate: u32,
        /// How many times audio came in: more than one means it streams.
        pub pieces: usize,
    }

    /// Reads `text` with the best Mac voice of `lang` through the engine
    /// the app uses, for the test that runs the main run loop
    /// (tests/mac_voices.rs). Never on the main thread.
    pub fn probe(lang: &str, text: &str) -> Result<Probe, String> {
        let lang = crate::language::Lang::from_tag(lang).ok_or("unknown language")?;
        let mut engine = AppleEngine::new();
        let voice = best_voice_for(&engine.voices, lang)
            .map(AppleVoice::id)
            .ok_or("no Mac voice of that language is installed")?;
        let mut samples = Vec::new();
        let mut sample_rate = 0;
        let mut pieces = 0;
        engine.synthesize_streaming(
            text,
            &voice,
            0,
            1.0,
            &mut |piece, rate| {
                pieces += 1;
                sample_rate = rate;
                samples.extend_from_slice(&piece);
            },
            &StreamControl::unbounded(),
        )?;
        Ok(Probe {
            voice,
            samples,
            sample_rate,
            pieces,
        })
    }

    pub struct AppleEngine {
        voices: Vec<AppleVoice>,
    }

    impl AppleEngine {
        pub fn new() -> Self {
            Self {
                voices: offered_voices(&system_voices()),
            }
        }

        /// The voice to read with: `voice` when it is installed, else the
        /// best of its language, else the first voice.
        fn resolve(&self, voice: &str) -> Result<String, String> {
            let wanted = AppleVoice::parse(voice);
            if let Some(found) = wanted.as_ref().and_then(|w| {
                self.voices
                    .iter()
                    .find(|v| v.identifier == w.identifier)
                    .or_else(|| best_voice_for(&self.voices, w.lang))
            }) {
                return Ok(found.identifier.clone());
            }
            self.voices
                .first()
                .map(|v| v.identifier.clone())
                .ok_or_else(|| "no Mac voice is installed".to_string())
        }
    }

    impl Default for AppleEngine {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SpeechEngine for AppleEngine {
        fn list_voices(&self) -> Vec<String> {
            self.voices.iter().map(AppleVoice::id).collect()
        }

        fn default_voice(&self) -> String {
            best_voice_for(&self.voices, crate::language::Lang::PtBr)
                .or(self.voices.first())
                .map(AppleVoice::id)
                .unwrap_or_default()
        }

        fn streams(&self) -> bool {
            true
        }

        /// The first read loads the voice: a short one now makes it fast.
        fn warmup(&mut self) {
            let voice = self.default_voice();
            if !voice.is_empty() {
                let _ = self.synthesize("Olá.", &voice, 0, 1.0);
            }
        }

        fn synthesize(
            &mut self,
            text: &str,
            voice: &str,
            style_index: usize,
            speed: f32,
        ) -> Result<SynthesisResult, String> {
            let mut samples = Vec::new();
            let mut sample_rate = 0;
            self.synthesize_streaming(
                text,
                voice,
                style_index,
                speed,
                &mut |piece, rate| {
                    sample_rate = rate;
                    samples.extend_from_slice(&piece);
                },
                &StreamControl::unbounded(),
            )?;
            Ok(SynthesisResult {
                samples,
                sample_rate,
            })
        }

        fn synthesize_streaming(
            &mut self,
            text: &str,
            voice: &str,
            _style_index: usize,
            speed: f32,
            on_audio: &mut AudioSink<'_>,
            control: &StreamControl<'_>,
        ) -> Result<(), String> {
            // The system's voices change while the app runs: a voice
            // downloaded after the load is one a read can choose.
            self.voices = offered_voices(&system_voices());
            let identifier = self.resolve(voice)?;
            speak(text, &identifier, speed, on_audio, control)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system(identifier: &str, name: &str, locale: &str, quality: Quality) -> SystemVoice {
        SystemVoice {
            identifier: identifier.into(),
            name: name.into(),
            locale: locale.into(),
            quality,
            special: false,
        }
    }

    #[test]
    fn a_voice_id_round_trips_and_keeps_its_language() {
        let voice = AppleVoice {
            lang: Lang::PtBr,
            quality: Quality::Enhanced,
            identifier: "com.apple.voice.enhanced.pt-BR.Luciana".into(),
            name: "Luciana".into(),
        };
        let id = voice.id();
        assert_eq!(
            id,
            "apple:pt-BR:enhanced:com.apple.voice.enhanced.pt-BR.Luciana:Luciana"
        );
        assert_eq!(AppleVoice::parse(&id), Some(voice));
        assert_eq!(lang_of_voice(&id), Some(Lang::PtBr));
        assert_eq!(lang_of_voice("pf_dora"), None);
        assert_eq!(AppleVoice::parse("apple:pt-BR:enhanced::x"), None);
        assert_eq!(AppleVoice::parse("apple:xx:enhanced:id:x"), None);
    }

    #[test]
    fn a_voice_is_the_same_whatever_its_name() {
        let pt = "apple:pt-BR:enhanced:com.apple.siri.natural.Sandra:Siri Voz 2";
        let en = "apple:pt-BR:enhanced:com.apple.siri.natural.Sandra:Siri Voice 2";
        assert_eq!(voice_key(pt), voice_key(en));
        assert_eq!(voice_key(pt), "com.apple.siri.natural.Sandra");
        assert_eq!(voice_key("pf_dora"), "pf_dora");
    }

    #[test]
    fn only_the_accents_the_app_reads_are_placed() {
        assert_eq!(lang_of_locale("pt-BR"), Some(Lang::PtBr));
        assert_eq!(lang_of_locale("pt-PT"), None);
        assert_eq!(lang_of_locale("en-US"), Some(Lang::EnUs));
        assert_eq!(lang_of_locale("en_GB"), Some(Lang::EnGb));
        assert_eq!(lang_of_locale("en-IN"), None);
        assert_eq!(lang_of_locale("es-MX"), Some(Lang::Es));
        assert_eq!(lang_of_locale("fr-CA"), Some(Lang::Fr));
        assert_eq!(lang_of_locale("zh-CN"), Some(Lang::Zh));
        assert_eq!(lang_of_locale("zh-HK"), None);
        assert_eq!(lang_of_locale("ja-JP"), Some(Lang::Ja));
        assert_eq!(lang_of_locale("kk-KZ"), None);
    }

    #[test]
    fn novelty_old_and_super_compact_voices_are_left_out() {
        let mut novelty = system(
            "com.apple.voice.compact.en-US.Bells",
            "Bells",
            "en-US",
            Quality::Default,
        );
        novelty.special = true;
        let voices = offered_voices(&[
            system(
                "com.apple.eloquence.pt-BR.Eddy",
                "Eddy",
                "pt-BR",
                Quality::Default,
            ),
            system(
                "com.apple.speech.synthesis.voice.Fred",
                "Fred",
                "en-US",
                Quality::Default,
            ),
            system(
                "com.apple.voice.super-compact.pt-BR.Luciana",
                "Luciana",
                "pt-BR",
                Quality::Default,
            ),
            system("com.apple.voice.Aman", "Aman", "en-IN", Quality::Default),
            novelty,
            system(
                "com.apple.voice.compact.pt-BR.Luciana",
                "Luciana",
                "pt-BR",
                Quality::Default,
            ),
        ]);
        let ids: Vec<_> = voices.iter().map(|v| v.identifier.as_str()).collect();
        assert_eq!(ids, ["com.apple.voice.compact.pt-BR.Luciana"]);
    }

    #[test]
    fn voices_come_by_language_then_best_first() {
        let voices = offered_voices(&[
            system(
                "com.apple.voice.compact.en-US.Samantha",
                "Samantha",
                "en-US",
                Quality::Default,
            ),
            system(
                "com.apple.voice.compact.pt-BR.Luciana",
                "Luciana",
                "pt-BR",
                Quality::Default,
            ),
            system(
                "com.apple.siri.natural.Sandra",
                "Voz 2",
                "pt-BR",
                Quality::Enhanced,
            ),
            system(
                "com.apple.voice.premium.pt-BR.Luciana",
                "Luciana",
                "pt-BR",
                Quality::Premium,
            ),
        ]);
        let names: Vec<_> = voices
            .iter()
            .map(|v| (v.lang, v.quality, v.name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                (Lang::PtBr, Quality::Premium, "Luciana"),
                (Lang::PtBr, Quality::Enhanced, "Siri Voz 2"),
                (Lang::PtBr, Quality::Default, "Luciana"),
                (Lang::EnUs, Quality::Default, "Samantha"),
            ]
        );
        assert_eq!(
            best_voice_for(&voices, Lang::EnUs).unwrap().name,
            "Samantha"
        );
        assert_eq!(
            best_voice_for(&voices, Lang::PtBr).unwrap().quality,
            Quality::Premium
        );
        assert!(best_voice_for(&voices, Lang::Ja).is_none());
    }

    #[test]
    fn the_card_lists_only_the_languages_with_a_voice() {
        let voices = offered_voices(&[
            system(
                "com.apple.voice.compact.en-US.Samantha",
                "Samantha",
                "en-US",
                Quality::Default,
            ),
            system(
                "com.apple.voice.compact.pt-BR.Luciana",
                "Luciana",
                "pt-BR",
                Quality::Default,
            ),
            system(
                "com.apple.voice.premium.pt-BR.Luciana",
                "Luciana",
                "pt-BR",
                Quality::Premium,
            ),
            system(
                "com.apple.voice.compact.zh-CN.Tingting",
                "Tingting",
                "zh-CN",
                Quality::Default,
            ),
        ]);
        assert_eq!(languages_of(&voices), ["pt", "en", "zh-Hans"]);
        assert!(languages_of(&[]).is_empty());
    }

    #[test]
    fn the_speed_maps_to_the_measured_rates() {
        assert_eq!(rate_for_speed(1.0), 0.5);
        assert_eq!(rate_for_speed(0.5), SLOWEST_RATE);
        assert_eq!(rate_for_speed(0.75), SLOWEST_RATE);
        assert!((rate_for_speed(1.6) - 0.6).abs() < 1e-6);
        let two = rate_for_speed(2.0);
        assert!(two > 0.65 && two < 0.7, "{two}");
        assert_eq!(rate_for_speed(10.0), 0.9);
        assert_eq!(rate_for_speed(f32::NAN), 0.5);
        let mut previous = 0.0;
        for step in 0..=40 {
            let rate = rate_for_speed(0.5 + step as f32 * 0.05);
            assert!(
                rate >= previous,
                "the rate never goes down as speed goes up"
            );
            previous = rate;
        }
    }

    #[test]
    fn the_model_is_offered_on_macos_only_and_never_downloads() {
        let entry = model_entry();
        assert_eq!(entry.engine_type, EngineType::AppleSystem);
        assert!(entry.is_downloaded && entry.components.is_empty() && entry.size_mb == 0);
        assert!(!entry.engine_type.is_remote());
        assert_eq!(offered_here(), cfg!(target_os = "macos"));
    }
}

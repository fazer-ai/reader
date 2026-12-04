//! The Mac voices read for real: `AVSpeechSynthesizer` hands its audio to
//! the main queue, so this test runs the main run loop (as the app's event
//! loop does) while a worker thread reads, which a cargo unit test cannot.
//!
//! Set MAC_VOICE_WAV=<path> to keep what it read, and MAC_VOICE_TEXT to
//! read another text.

#[cfg(target_os = "macos")]
fn main() {
    use objc2_foundation::{NSDate, NSRunLoop};
    use std::time::{Duration, Instant};

    let text: &'static str = match std::env::var("MAC_VOICE_TEXT") {
        Ok(text) => Box::leak(text.into_boxed_str()),
        Err(_) => "Olá, tudo bem? Esta é a voz do Mac lendo pelo fazer.ai reader.",
    };
    assert!(
        fazer_ai_reader_lib::mac_voice_probe("pt-BR", text).is_err(),
        "a read on the main thread must refuse, not wait on itself"
    );

    let worker = std::thread::spawn(move || fazer_ai_reader_lib::mac_voice_probe("pt-BR", text));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !worker.is_finished() {
        assert!(Instant::now() < deadline, "the Mac voice did not finish");
        NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.02));
    }
    let probe = match worker.join().expect("the read panicked") {
        Ok(probe) => probe,
        Err(e) if e.contains("no Mac voice") => {
            println!("mac_voices: skipped, no pt-BR voice on this Mac");
            return;
        }
        Err(e) => panic!("the Mac voice failed: {e}"),
    };
    let seconds = probe.samples.len() as f32 / probe.sample_rate as f32;
    let peak = probe.samples.iter().fold(0f32, |m, s| m.max(s.abs()));
    println!(
        "mac_voices: {} read {seconds:.1}s at {} Hz in {} pieces, peak {peak:.2}",
        probe.voice, probe.sample_rate, probe.pieces
    );
    assert!(probe.voice.starts_with("apple:pt-BR:"), "{}", probe.voice);
    assert!(probe.sample_rate >= 8_000, "{}", probe.sample_rate);
    assert!(seconds > 1.5 && seconds < 120.0, "{seconds}");
    assert!(peak > 0.05, "silent audio (peak {peak})");
    assert!(probe.pieces > 1, "the audio came in one piece");

    if let Ok(path) = std::env::var("MAC_VOICE_WAV") {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: probe.sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wav = hound::WavWriter::create(&path, spec).unwrap();
        for s in &probe.samples {
            wav.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                .unwrap();
        }
        wav.finalize().unwrap();
        println!("mac_voices: wrote {path}");
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {}

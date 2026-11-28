//! Streaming band-limited resampler for a read's audio: windowed sinc,
//! any pair of rates (191999 to 192000 Hz included), fixed memory.
//!
//! Each output sample is computed at its exact position in the input
//! (`n * from / to`, kept as integers so long reads never drift) from the
//! input samples within the filter's reach. The filter is centered, so the
//! output has no delay; [`SincResampler::finish`] treats the input past its
//! end as silence and emits exactly `round(input * to / from)` samples. When
//! the rate goes down, the cutoff follows the new Nyquist frequency, so
//! nothing above it folds back into the audible band.

/// Zero crossings of the sinc kept on each side of the center. With the
/// Blackman-Harris window the transition from passband to stopband spans
/// about a quarter of the cutoff frequency at 32.
const ZERO_CROSSINGS: usize = 32;
/// Kernel table resolution, in points per zero crossing.
const TABLE_RES: usize = 512;
/// Cutoff as a fraction of the lower Nyquist frequency, placed so the
/// transition band ends at that Nyquist frequency: at least 60 dB down from
/// there on, with speech kept up to about three quarters of it.
const CUTOFF: f64 = 0.88;

pub struct SincResampler {
    from: u64,
    to: u64,
    /// Cutoff relative to the input Nyquist frequency.
    cutoff: f64,
    /// Reach of the filter on each side, in input samples.
    half_width: usize,
    /// `sinc(u) * blackman_harris(u / ZERO_CROSSINGS)` for `u` in
    /// `[0, ZERO_CROSSINGS]`, `TABLE_RES` points per unit.
    table: Vec<f32>,
    /// Input still within reach; `history[0]` is input sample `base`.
    history: Vec<f32>,
    base: u64,
    /// Input samples taken so far.
    consumed: u64,
    /// Output samples produced so far.
    produced: u64,
}

impl SincResampler {
    /// `from` and `to` are sample rates in Hz, both above zero.
    pub fn new(from: u32, to: u32) -> Self {
        let (from, to) = (u64::from(from.max(1)), u64::from(to.max(1)));
        let cutoff = (to as f64 / from as f64).min(1.0) * CUTOFF;
        let half_width = (ZERO_CROSSINGS as f64 / cutoff).ceil() as usize;
        let table = (0..=ZERO_CROSSINGS * TABLE_RES + 1)
            .map(|i| {
                let u = i as f64 / TABLE_RES as f64;
                let sinc = if u == 0.0 {
                    1.0
                } else {
                    (std::f64::consts::PI * u).sin() / (std::f64::consts::PI * u)
                };
                let t = (u / ZERO_CROSSINGS as f64).min(1.0);
                // Blackman-Harris (4 terms): about 92 dB sidelobes.
                let pi = std::f64::consts::PI;
                let window = 0.35875
                    + 0.48829 * (pi * t).cos()
                    + 0.14128 * (2.0 * pi * t).cos()
                    + 0.01168 * (3.0 * pi * t).cos();
                (sinc * window) as f32
            })
            .collect();
        Self {
            from,
            to,
            cutoff,
            half_width,
            table,
            history: Vec::new(),
            base: 0,
            consumed: 0,
            produced: 0,
        }
    }

    /// Input samples held for the filter (bounded by its reach plus the
    /// last piece pushed).
    pub fn held(&self) -> usize {
        self.history.len()
    }

    /// Filter weight at `x` input samples from the center.
    fn kernel(&self, x: f64) -> f32 {
        let u = x.abs() * self.cutoff;
        if u >= ZERO_CROSSINGS as f64 {
            return 0.0;
        }
        let pos = u * TABLE_RES as f64;
        let i = pos as usize;
        let frac = (pos - i as f64) as f32;
        let a = self.table[i];
        let b = self.table[i + 1];
        (a + (b - a) * frac) * self.cutoff as f32
    }

    /// Input sample `index`, silence outside what was pushed.
    fn input(&self, index: i64) -> f32 {
        if index < self.base as i64 {
            return 0.0;
        }
        self.history
            .get((index - self.base as i64) as usize)
            .copied()
            .unwrap_or(0.0)
    }

    /// Output sample `n`.
    fn sample(&self, n: u64) -> f32 {
        let num = u128::from(n) * u128::from(self.from);
        let whole = (num / u128::from(self.to)) as i64;
        let frac = (num % u128::from(self.to)) as f64 / self.to as f64;
        let reach = self.half_width as i64;
        let mut acc = 0.0_f32;
        for k in (whole - reach + 1)..=(whole + reach) {
            let x = (whole - k) as f64 + frac;
            acc += self.input(k) * self.kernel(x);
        }
        acc
    }

    /// Input index of output `n`'s center.
    fn center(&self, n: u64) -> u64 {
        ((u128::from(n) * u128::from(self.from)) / u128::from(self.to)) as u64
    }

    /// Takes more input; hands what can be computed to `emit`.
    pub fn push(&mut self, input: &[f32], emit: &mut dyn FnMut(&[f32])) {
        self.history.extend_from_slice(input);
        self.consumed += input.len() as u64;
        let mut out = Vec::new();
        // Output `n` needs input up to `center + half_width`.
        while self.center(self.produced) + (self.half_width as u64) < self.consumed {
            out.push(self.sample(self.produced));
            self.produced += 1;
        }
        // Drop input no later output can reach.
        let keep_from = self
            .center(self.produced)
            .saturating_sub(self.half_width as u64);
        if keep_from > self.base {
            let drop = ((keep_from - self.base) as usize).min(self.history.len());
            self.history.drain(..drop);
            self.base += drop as u64;
        }
        if !out.is_empty() {
            emit(&out);
        }
    }

    /// No more input: drains the filter (the input past the end counts as
    /// silence) up to `round(input * to / from)` samples, then resets.
    pub fn finish(&mut self, emit: &mut dyn FnMut(&[f32])) {
        let total = (u128::from(self.consumed) * u128::from(self.to) + u128::from(self.from) / 2)
            / u128::from(self.from);
        let mut out = Vec::new();
        while u128::from(self.produced) < total {
            out.push(self.sample(self.produced));
            self.produced += 1;
        }
        if !out.is_empty() {
            emit(&out);
        }
        self.history.clear();
        self.base = 0;
        self.consumed = 0;
        self.produced = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: &[f32], from: u32, to: u32, piece: usize) -> Vec<f32> {
        let mut resampler = SincResampler::new(from, to);
        let mut out = Vec::new();
        for part in input.chunks(piece.max(1)) {
            resampler.push(part, &mut |o| out.extend_from_slice(o));
            assert!(resampler.held() <= part.len() + 2 * resampler.half_width + 2);
        }
        resampler.finish(&mut |o| out.extend_from_slice(o));
        out
    }

    /// A sine computed in f64: in f32 the phase of a long tone loses
    /// precision, which shows up as broadband noise around -60 dB.
    fn tone(freq: f32, rate: u32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .map(|i| {
                let phase = std::f64::consts::TAU * f64::from(freq) * i as f64 / f64::from(rate);
                (phase.sin() * 0.5) as f32
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn emits_the_expected_count_for_any_pair_of_rates() {
        for (from, to) in [
            (191_999, 192_000),
            (192_000, 191_999),
            (44_100, 24_000),
            (22_050, 24_000),
            (8_000, 24_000),
            (8_000, 192_000),
            (48_000, 24_000),
            (192_000, 8_000),
        ] {
            for len in [1usize, 37, 4_000, 95_999] {
                let input = vec![0.25_f32; len];
                let out = run(&input, from, to, 1_000);
                let expected =
                    ((len as u128 * to as u128 + from as u128 / 2) / from as u128) as usize;
                assert_eq!(out.len(), expected, "{from}->{to}, {len} samples");
            }
        }
    }

    #[test]
    fn a_short_chunk_at_an_odd_rate_is_not_dropped() {
        // Half a second at 191999 Hz into a 192 kHz read.
        let out = run(&tone(1_000.0, 191_999, 0.5), 191_999, 192_000, 4_096);
        assert!(out.len().abs_diff(96_000) <= 1, "{}", out.len());
        assert!(rms(&out[2_000..94_000]) > 0.3);
    }

    #[test]
    fn keeps_a_steady_level_and_audible_tones() {
        for (from, to) in [
            (44_100, 24_000),
            (22_050, 24_000),
            (8_000, 24_000),
            (191_999, 192_000),
        ] {
            let out = run(&vec![0.5; from as usize], from, to, 777);
            let middle = &out[out.len() / 4..out.len() * 3 / 4];
            assert!(
                middle.iter().all(|s| (s - 0.5).abs() < 0.01),
                "{from}->{to}: DC level drifted"
            );
            let out = run(&tone(500.0, from, 1.0), from, to, 777);
            let middle = &out[out.len() / 4..out.len() * 3 / 4];
            assert!(
                (rms(middle) - 0.354).abs() < 0.02,
                "{from}->{to}: {}",
                rms(middle)
            );
        }
    }

    #[test]
    fn going_down_filters_what_the_new_rate_cannot_carry() {
        // 20 kHz at 48 kHz into 24 kHz: above the new Nyquist (12 kHz).
        let out = run(&tone(20_000.0, 48_000, 1.0), 48_000, 24_000, 1_000);
        assert!(
            rms(&out[1_000..23_000]) < 0.01,
            "{}",
            rms(&out[1_000..23_000])
        );
        let out = run(&tone(10_000.0, 192_000, 1.0), 192_000, 8_000, 9_999);
        assert!(rms(&out[500..7_500]) < 0.01);
    }

    fn db(ratio: f32) -> f32 {
        20.0 * ratio.max(1e-12).log10()
    }

    /// At least 60 dB down just above the output Nyquist frequency, and
    /// speech frequencies kept, in the down conversions a read can hit.
    #[test]
    fn stopband_starts_at_the_output_nyquist_frequency() {
        let input_rms = 0.5 / std::f32::consts::SQRT_2;
        for (from, to, stop_hz, pass_hz) in [
            (192_000, 8_000, 4_050.0, 3_000.0),
            (48_000, 24_000, 12_150.0, 9_000.0),
            (44_100, 22_050, 11_100.0, 8_000.0),
            (191_999, 24_000, 12_150.0, 9_000.0),
        ] {
            let out = run(&tone(stop_hz, from, 1.0), from, to, 4_096);
            let middle = &out[out.len() / 5..out.len() * 4 / 5];
            let attenuation = db(rms(middle) / input_rms);
            assert!(
                attenuation <= -60.0,
                "{from}->{to}: {stop_hz} Hz only {attenuation:.1} dB down"
            );
            let out = run(&tone(pass_hz, from, 1.0), from, to, 4_096);
            let middle = &out[out.len() / 5..out.len() * 4 / 5];
            let gain = db(rms(middle) / input_rms);
            assert!(gain > -1.0, "{from}->{to}: {pass_hz} Hz at {gain:.1} dB");
        }
    }

    #[test]
    fn the_result_does_not_depend_on_piece_sizes() {
        let input = tone(700.0, 44_100, 0.3);
        let whole = run(&input, 44_100, 24_000, input.len());
        for piece in [1, 13, 512, 4_096] {
            let pieces = run(&input, 44_100, 24_000, piece);
            assert_eq!(pieces.len(), whole.len());
            assert!(pieces.iter().zip(&whole).all(|(a, b)| (a - b).abs() < 1e-6));
        }
    }
}

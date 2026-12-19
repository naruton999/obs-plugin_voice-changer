use std::collections::VecDeque;
use std::f32::consts::PI;

use crate::stages::DspStage;

/// F0 analysis window (40 ms) and hop (10 ms).
const F0_FRAME_SECONDS: f32 = 0.040;
const F0_HOP_SECONDS: f32 = 0.010;
/// Low-creaky / questioning speech can dip to ~50-60 Hz.
const MIN_F0: f32 = 50.0;
/// High notes are tracked up to 1 kHz. The previous 400 Hz limit caused
/// soprano/falsetto notes to fall back to the unvoiced grain spacing.
const MAX_F0: f32 = 1_000.0;
/// YIN cumulative mean normalized difference threshold (lower = more
/// periodic). The fallback accepts a weaker periodic frame when no dip is
/// below the primary threshold.
const VOICING_THRESHOLD: f32 = 0.05;
const VOICING_FALLBACK_THRESHOLD: f32 = 0.35;
/// A fallback frame is still used for pitch shifting when its YIN minimum is
/// below this value (soft/breathy voice). Noisier frames are treated as
/// unvoiced so the phrase ending does not warble.
const F0_CONFIDENCE_LIMIT: f32 = 0.25;
/// Longest pitch period used for grains (20 ms) and the shortest (1 ms).
const MAX_PERIOD_SECONDS: f32 = 0.020;
const MIN_PERIOD_SECONDS: f32 = 0.001;
/// Processing latency. This also covers the F0 window and one grain look-ahead.
const LATENCY_SECONDS: f32 = 0.064;
/// Internal output chunk. Processing in fixed chunks makes the stage
/// independent of the caller's block size.
const OUTPUT_CHUNK: usize = 512;
/// Overlap-add ring capacity. Large enough for the latency plus one grain.
const ACC_CAPACITY: usize = 16_384;
const F0_CAPACITY: usize = 8_192;
const MARK_CAPACITY: usize = 2_048;

/// Latency used by both the stage and the UI estimate.
pub(crate) fn latency_samples_for(sample_rate: f32) -> usize {
    let sample_rate = if sample_rate.is_finite() && sample_rate > 0.0 {
        sample_rate
    } else {
        48_000.0
    };
    let frame = (F0_FRAME_SECONDS * sample_rate).round() as usize;
    let hop = (F0_HOP_SECONDS * sample_rate).round() as usize;
    let max_period = (MAX_PERIOD_SECONDS * sample_rate).round() as usize;
    // The F0 median looks two frames ahead, and one grain is emitted ahead.
    let needed = frame + 2 * hop + max_period / 2 + 2 * OUTPUT_CHUNK + 32;
    ((LATENCY_SECONDS * sample_rate).round() as usize).max(needed)
}

/// Pitch-synchronous overlap-add pitch shifter with grain-resampled formants.
///
/// The grains are not resampled for pitch; the output pitch is set by the
/// grain spacing. Formants are shifted by resampling each grain, which avoids
/// the separate STFT formant stage and its second spectral layer.
pub(crate) struct PsolaPitch {
    sample_rate: f32,
    semitones: f32,
    formant_semitones: f32,

    history: Vec<f32>,
    history_base: u64,
    history_keep: usize,
    history_cap: usize,
    input_len: u64,

    f0_raw: Vec<f32>,
    /// YIN minimum per F0 frame (lower is more periodic).
    f0_confidence: Vec<f32>,
    f0_base: u64,
    next_f0_frame: u64,
    /// Scratch buffer for the YIN difference / cumulative mean function
    /// (allocated in `new`).
    yin: Vec<f32>,

    /// Pitch marks are kept as fractional sample positions so the lattice can
    /// follow the waveform instead of drifting by a sample every period.
    marks: VecDeque<f64>,
    next_mark: f64,
    last_mark: Option<f64>,

    output_pos: f64,
    acc: VecDeque<f32>,
    weight: VecDeque<f32>,
    acc_base: u64,

    out_fifo: VecDeque<f32>,
    fifo_cap: usize,
    latency: usize,
}

impl PsolaPitch {
    pub(crate) fn new(sample_rate: f32, max_block_size: usize) -> Self {
        assert!(
            sample_rate.is_finite() && sample_rate > 0.0,
            "sample_rate must be finite and positive"
        );
        assert!(max_block_size > 0, "max_block_size must be positive");

        let latency = latency_samples_for(sample_rate);
        let frame = (F0_FRAME_SECONDS * sample_rate).round() as usize;
        let max_period = (MAX_PERIOD_SECONDS * sample_rate).round() as usize;
        let history_keep = latency + frame + max_period + 2 * OUTPUT_CHUNK + 32;
        let history_cap = history_keep + 2 * OUTPUT_CHUNK + frame;
        let fifo_cap = latency + OUTPUT_CHUNK + 2 * max_period + 256;
        let max_lag = (sample_rate / MIN_F0).ceil() as usize + 2;

        let mut stage = Self {
            sample_rate,
            semitones: 0.0,
            formant_semitones: 0.0,
            history: Vec::with_capacity(history_cap),
            history_base: 0,
            history_keep,
            history_cap,
            input_len: 0,
            f0_raw: Vec::with_capacity(F0_CAPACITY),
            f0_confidence: Vec::with_capacity(F0_CAPACITY),
            f0_base: 0,
            next_f0_frame: 0,
            yin: vec![0.0; max_lag + 3],
            marks: VecDeque::with_capacity(MARK_CAPACITY),
            next_mark: 0.0,
            last_mark: None,
            output_pos: 0.0,
            acc: VecDeque::with_capacity(ACC_CAPACITY),
            weight: VecDeque::with_capacity(ACC_CAPACITY),
            acc_base: 0,
            out_fifo: VecDeque::with_capacity(fifo_cap),
            fifo_cap,
            latency,
        };
        stage.reset();
        stage
    }

    pub(crate) fn set_params(&mut self, semitones: f32, formant_semitones: f32) {
        self.semitones = sanitize(semitones);
        self.formant_semitones = sanitize(formant_semitones).clamp(-12.0, 12.0);
    }

    pub(crate) fn reset(&mut self) {
        self.history.clear();
        self.history_base = 0;
        self.input_len = 0;
        self.f0_raw.clear();
        self.f0_confidence.clear();
        self.f0_base = 0;
        self.next_f0_frame = 0;
        self.marks.clear();
        self.next_mark = 0.0;
        self.last_mark = None;
        self.output_pos = 0.0;
        self.acc.clear();
        self.weight.clear();
        self.acc_base = 0;
        self.out_fifo.clear();
        for _ in 0..self.latency {
            self.out_fifo.push_back(0.0);
        }
    }

    pub(crate) fn latency_samples(&self) -> usize {
        self.latency
    }

    fn hop(&self) -> usize {
        (F0_HOP_SECONDS * self.sample_rate).round() as usize
    }

    fn frame_len(&self) -> usize {
        (F0_FRAME_SECONDS * self.sample_rate).round() as usize
    }

    fn max_period(&self) -> f32 {
        MAX_PERIOD_SECONDS * self.sample_rate
    }

    fn history_get(&self, position: u64) -> f32 {
        if position < self.history_base || position >= self.input_len {
            return 0.0;
        }
        self.history
            .get((position - self.history_base) as usize)
            .copied()
            .unwrap_or(0.0)
    }

    fn history_at(&self, position: f64) -> f32 {
        if position < 0.0 {
            return 0.0;
        }
        let base = position.floor() as i64;
        let fraction = (position - base as f64) as f32;
        if fraction <= f32::EPSILON {
            return self.history_index(base);
        }
        let p0 = self.history_index(base - 1);
        let p1 = self.history_index(base);
        let p2 = self.history_index(base + 1);
        let p3 = self.history_index(base + 2);
        let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
        let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
        let c = -0.5 * p0 + 0.5 * p2;
        ((a * fraction + b) * fraction + c) * fraction + p1
    }

    fn history_index(&self, index: i64) -> f32 {
        if index < 0 {
            return 0.0;
        }
        self.history_get(index as u64)
    }

    #[cfg(test)]
    fn estimate_f0(&mut self, start: u64) -> f32 {
        self.estimate_f0_with_confidence(start).0
    }

    fn estimate_f0_with_confidence(&mut self, start: u64) -> (f32, f32) {
        let frame_len = self.frame_len();
        let min_lag = ((self.sample_rate / MAX_F0).round() as usize).max(2);
        let max_lag = ((self.sample_rate / MIN_F0).round() as usize).min(frame_len / 2);
        if start < self.history_base || min_lag >= max_lag {
            return (0.0, 1.0);
        }
        let local = (start - self.history_base) as usize;
        if local + frame_len > self.history.len() {
            return (0.0, 1.0);
        }
        // Run the periodicity analysis on the raw signal. A low-passed copy
        // can leave a single strong formant harmonic and make the tracker
        // lock onto that harmonic instead of the fundamental.
        let frame = &self.history[local..local + frame_len];
        let mean = frame.iter().sum::<f32>() / frame_len as f32;
        let mut energy = 0.0f64;
        for value in frame {
            let centered = *value as f64 - mean as f64;
            energy += centered * centered;
        }
        if energy < 1e-4 {
            return (0.0, 1.0);
        }

        // YIN difference function with a fixed comparison window. Using the
        // first local minimum below the threshold avoids the octave-down
        // errors of a plain global autocorrelation maximum and does not need
        // a shorter-lag tie break that can jump to a formant harmonic.
        let limit = max_lag + 1;
        let window = frame_len - limit;
        if window < 2 || self.yin.len() < limit + 2 {
            return (0.0, 1.0);
        }
        self.yin[0] = 0.0;
        for lag in 1..=limit {
            let mut difference = 0.0f32;
            for i in 0..window {
                let delta = frame[i] - frame[i + lag];
                difference += delta * delta;
            }
            self.yin[lag] = difference;
        }
        let mut running = 0.0f32;
        for (lag, value) in self.yin.iter_mut().enumerate().take(limit + 1).skip(1) {
            let difference = *value;
            running += difference;
            *value = if running > 1e-12 {
                difference * lag as f32 / running
            } else {
                1.0
            };
        }

        let mut chosen = None;
        for lag in min_lag..=max_lag {
            if self.yin[lag] < VOICING_THRESHOLD {
                let mut best = lag;
                while best < max_lag && self.yin[best + 1] < self.yin[best] {
                    best += 1;
                }
                chosen = Some(best);
                break;
            }
        }
        // A fallback minimum is a soft/breathy frame. Return its YIN minimum
        // as confidence so the downstream filter can keep legitimate breathy
        // voicing while dropping noisy near-unvoiced frames.
        let chosen = match chosen {
            Some(lag) => lag,
            None => {
                let mut best = min_lag;
                for lag in (min_lag + 1)..=max_lag {
                    if self.yin[lag] < self.yin[best] {
                        best = lag;
                    }
                }
                if self.yin[best] > VOICING_FALLBACK_THRESHOLD {
                    return (0.0, 1.0);
                }
                // Prefer the shortest equivalent period if the minimum also
                // occurs at an integer fraction of the selected lag.
                let mut reduced = true;
                while reduced {
                    reduced = false;
                    for factor in 2..=4 {
                        if best >= factor * min_lag {
                            let candidate = best / factor;
                            if self.yin[candidate] <= self.yin[best] + 0.02 {
                                best = candidate;
                                reduced = true;
                                break;
                            }
                        }
                    }
                }
                best
            }
        };

        // Parabolic interpolation around the minimum removes period
        // quantization, which otherwise makes pitch marks drift against the
        // waveform and spoils overlap-add coherence.
        let previous = self.yin[chosen.saturating_sub(1)] as f64;
        let current = self.yin[chosen] as f64;
        let next = self.yin[(chosen + 1).min(limit)] as f64;
        let denominator = previous - 2.0 * current + next;
        let delta = if denominator.abs() > 1e-12 {
            (0.5 * (previous - next) / denominator).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        let confidence = self.yin[chosen];
        (
            self.sample_rate / (chosen as f64 + delta) as f32,
            confidence,
        )
    }

    fn compute_f0(&mut self) {
        let hop = self.hop();
        let frame_len = self.frame_len();
        while (self.next_f0_frame as usize * hop + frame_len) as u64 <= self.input_len {
            let start = self.next_f0_frame * hop as u64;
            let (f0, confidence) = self.estimate_f0_with_confidence(start);
            let accepted = if f0 > 0.0 && confidence <= VOICING_FALLBACK_THRESHOLD {
                f0
            } else {
                0.0
            };
            self.f0_raw.push(accepted);
            self.f0_confidence
                .push(if accepted > 0.0 { confidence } else { 1.0 });
            self.next_f0_frame += 1;
            if self.f0_raw.len() > F0_CAPACITY {
                let drop = self.f0_raw.len() - F0_CAPACITY / 2;
                self.f0_raw.drain(..drop);
                self.f0_confidence.drain(..drop);
                self.f0_base += drop as u64;
            }
        }
    }

    fn period_at(&self, position: f64) -> Option<(f32, bool)> {
        if position < 0.0 {
            return Some((self.max_period() * 0.5, false));
        }
        let hop = self.hop() as f64;
        let frame = (position / hop) as u64;
        if frame + 2 >= self.next_f0_frame || frame < self.f0_base {
            return None;
        }
        let lo = frame.saturating_sub(2).max(self.f0_base);
        let hi = (frame + 2).min(self.next_f0_frame - 1);
        let mut strong = [0.0f32; 5];
        let mut strong_count = 0usize;
        let mut weak = [0.0f32; 5];
        let mut weak_count = 0usize;
        for index in lo..=hi {
            let slot = (index - self.f0_base) as usize;
            let value = self.f0_raw[slot];
            if value <= 0.0 {
                continue;
            }
            let confidence = self.f0_confidence[slot];
            if confidence <= VOICING_THRESHOLD {
                strong[strong_count] = value;
                strong_count += 1;
            }
            if confidence <= F0_CONFIDENCE_LIMIT {
                weak[weak_count] = value;
                weak_count += 1;
            }
        }
        let (values, count) = if strong_count > 0 {
            (&mut strong, strong_count)
        } else {
            (&mut weak, weak_count)
        };
        if count > 0 {
            values[..count].sort_by(|a, b| a.partial_cmp(b).unwrap());
            let f0 = values[count / 2];
            let period = (self.sample_rate / f0)
                .clamp(MIN_PERIOD_SECONDS * self.sample_rate, self.max_period());
            return Some((period, true));
        }

        // Unvoiced: reuse the most recent confident period for a short
        // hangover so a breathy phrase ending does not jump to a different
        // grain spacing (heard as a little "koro/kara" roll).
        let lookback = frame.saturating_sub(20).max(self.f0_base);
        for index in (lookback..=frame.min(self.next_f0_frame - 1)).rev() {
            let slot = (index - self.f0_base) as usize;
            let f0 = self.f0_raw[slot];
            if f0 > 0.0 && self.f0_confidence[slot] <= F0_CONFIDENCE_LIMIT {
                let period = (self.sample_rate / f0)
                    .clamp(MIN_PERIOD_SECONDS * self.sample_rate, self.max_period());
                return Some((period, false));
            }
        }
        Some((self.max_period() * 0.5, false))
    }

    fn generate_marks(&mut self) {
        let pitch_ratio = 2f64.powf(self.semitones as f64 / 12.0);
        while let Some((input_period, voiced)) = self.period_at(self.next_mark) {
            if self.next_mark >= self.input_len as f64 {
                break;
            }
            // Voiced marks follow the source pitch period; unvoiced marks are
            // denser so each mark is used once at the same output spacing as
            // the surrounding voiced grains. This avoids both repeated noise
            // grains and a pitch-drop glitch when a phrase ends in breath.
            let mark_period = if voiced {
                input_period as f64
            } else {
                input_period as f64 / pitch_ratio
            };
            // Keep a fractional lattice rather than snapping to local peaks.
            // Peak snapping can switch between harmonic ripples and jitter the
            // mark phase, which cancels high frequencies and sounds muffled.
            self.marks.push_back(self.next_mark);
            self.next_mark += mark_period;
            if self.marks.len() > MARK_CAPACITY {
                self.marks.pop_front();
            }
        }
    }

    fn push_acc(&mut self, index: usize, value: f32, weight: f32) {
        while self.acc.len() <= index {
            self.acc.push_back(0.0);
        }
        while self.weight.len() <= index {
            self.weight.push_back(0.0);
        }
        self.acc[index] += value;
        self.weight[index] += weight;
    }

    fn flush_until(&mut self, safe_time: f64) {
        while (self.acc_base as f64) < safe_time {
            let Some(sample) = self.acc.pop_front() else {
                break;
            };
            let weight = self.weight.pop_front().unwrap_or(0.0);
            let value = if weight > 1e-4 { sample / weight } else { 0.0 };
            if self.out_fifo.len() < self.fifo_cap {
                self.out_fifo.push_back(value);
            }
            self.acc_base += 1;
        }
    }

    fn synthesize(&mut self) {
        let pitch_ratio = 2f64.powf(self.semitones as f64 / 12.0);
        let formant_ratio = 2f64
            .powf(self.formant_semitones as f64 / 12.0)
            .clamp(0.5, 2.0);
        let max_grain_half =
            (self.max_period() as f64 / formant_ratio).max(self.max_period() as f64 / pitch_ratio);

        while self.output_pos + max_grain_half < self.input_len as f64 {
            let Some((input_period, _voiced)) = self.period_at(self.output_pos) else {
                break;
            };
            let output_period = (input_period as f64 / pitch_ratio).max(8.0);

            while let Some(&front) = self.marks.front() {
                if front < self.output_pos {
                    self.last_mark = Some(front);
                    self.marks.pop_front();
                } else {
                    break;
                }
            }
            let next = self.marks.front().copied();
            let mark = match (self.last_mark, next) {
                (Some(last), Some(next)) => {
                    if (self.output_pos - last).abs() <= (next - self.output_pos).abs() {
                        last
                    } else {
                        next
                    }
                }
                (Some(last), None) => last,
                (None, Some(next)) => next,
                (None, None) => break,
            };

            let natural_len = (2.0 * input_period as f64) / formant_ratio;
            // Keep at least two overlapping Hann windows so the amplitude
            // does not ripple at the grain rate (especially when formants are
            // shifted more than pitch).
            let min_overlap_len = 2.0 * output_period;
            let max_len = (2.0 * self.max_period() as f64 / formant_ratio).max(2.0);
            let out_len = natural_len
                .max(min_overlap_len)
                .min(max_len)
                .round()
                .max(2.0) as usize;
            let source_span = out_len as f64 * formant_ratio;
            let source_start = mark - source_span * 0.5;
            let dest_start = self.output_pos - out_len as f64 * 0.5;
            let last_u = (out_len.saturating_sub(1)).max(1) as f64;
            // Evaluate the grain directly on the output sample grid. Scattering
            // fractional destinations through a 2-tap interpolator acted as a
            // per-grain low-pass filter and made the voice sound muffled.
            let first_dest = dest_start.ceil().max(0.0).max(self.acc_base as f64) as u64;
            let max_dest = self.acc_base + ACC_CAPACITY as u64 - 1;
            let last_dest = (dest_start + last_u).floor().min(max_dest as f64) as u64;
            if last_dest >= first_dest {
                for dest_abs in first_dest..=last_dest {
                    let u = dest_abs as f64 - dest_start;
                    let source = source_start + u * formant_ratio;
                    if source < 0.0 || source >= self.input_len as f64 {
                        continue;
                    }
                    let phase = (u / last_u) as f32;
                    let hann = 0.5 - 0.5 * (2.0 * PI * phase).cos();
                    // Analysis*synthesis Hann product. Normalizing by the
                    // same window squared keeps the summed window constant
                    // instead of adding a pitch-rate amplitude ripple.
                    let window = hann * hann;
                    let sample = self.history_at(source);
                    let index = (dest_abs - self.acc_base) as usize;
                    self.push_acc(index, sample * window, window);
                }
            }

            self.output_pos += output_period;
            self.flush_until(self.output_pos - max_grain_half - 2.0);
        }
    }
}

impl PsolaPitch {
    fn process_chunk(&mut self, buf: &mut [f32]) {
        let len = buf.len();
        if self.history.len() + len > self.history_cap {
            let drop = self.history.len() + len - self.history_keep;
            if drop > 0 {
                self.history.drain(..drop);
                self.history_base += drop as u64;
            }
        }
        self.history.extend_from_slice(buf);
        self.input_len += len as u64;

        self.compute_f0();
        self.generate_marks();
        self.synthesize();

        for sample in buf.iter_mut() {
            *sample = self.out_fifo.pop_front().unwrap_or(0.0);
        }
    }
}

impl DspStage for PsolaPitch {
    fn process(&mut self, buf: &mut [f32]) {
        if buf.is_empty() {
            return;
        }
        self.process_chunk(buf);
    }
}

fn sanitize(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-12.0, 12.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process_blocks(stage: &mut PsolaPitch, input: &[f32], block: usize) -> Vec<f32> {
        let mut output = input.to_vec();
        for chunk in output.chunks_mut(block) {
            stage.process(chunk);
        }
        output
    }

    #[test]
    fn block_size_does_not_change_output() {
        let sample_rate = 48_000.0;
        let input: Vec<f32> = (0..48_000)
            .map(|i| {
                0.2 * (2.0 * PI * 220.0 * i as f32 / sample_rate).sin()
                    + 0.1 * (2.0 * PI * 440.0 * i as f32 / sample_rate).sin()
            })
            .collect();
        let mut small = PsolaPitch::new(sample_rate, 2048);
        let mut large = PsolaPitch::new(sample_rate, 2048);
        small.set_params(11.0, 5.0);
        large.set_params(11.0, 5.0);
        let out_small = process_blocks(&mut small, &input, 480);
        let out_large = process_blocks(&mut large, &input, 1024);
        for (index, (a, b)) in out_small.iter().zip(out_large.iter()).enumerate() {
            if (a - b).abs() >= 2e-3 {
                panic!("index = {index}, a = {a}, b = {b}");
            }
        }
    }

    #[test]
    fn output_is_finite_and_delayed() {
        let sample_rate = 48_000.0;
        let mut stage = PsolaPitch::new(sample_rate, 2048);
        stage.set_params(11.0, 5.0);
        let mut input = vec![0.0f32; 48_000];
        input[0] = 0.5;
        let output = process_blocks(&mut stage, &input, 480);
        assert!(output.iter().all(|x| x.is_finite()));
        let latency = stage.latency_samples();
        assert!(
            output[..latency.min(output.len())]
                .iter()
                .all(|x| *x == 0.0)
        );
        assert_ne!(output[latency..].iter().map(|x| x.abs()).sum::<f32>(), 0.0);
    }

    fn harmonic_signal(sample_rate: f32, len: usize, f0: f32) -> Vec<f32> {
        (0..len)
            .map(|i| {
                let t = i as f32 / sample_rate;
                let mut value = 0.0;
                let mut harmonic = 1;
                while f0 * harmonic as f32 <= 1_200.0 {
                    value += (2.0 * PI * f0 * harmonic as f32 * t).sin() / harmonic as f32;
                    harmonic += 1;
                }
                value * 0.1
            })
            .collect()
    }

    #[test]
    fn estimates_f0_across_range() {
        let sample_rate = 48_000.0;
        for f0 in [80.0f32, 120.0, 220.0, 350.0, 450.0, 600.0, 800.0] {
            let signal = harmonic_signal(sample_rate, 8_192, f0);
            let mut stage = PsolaPitch::new(sample_rate, 2048);
            stage.history = signal;
            stage.input_len = stage.history.len() as u64;
            let estimated = stage.estimate_f0(0);
            assert!(
                (estimated - f0).abs() / f0 < 0.03,
                "f0 = {f0}, estimated = {estimated}"
            );
        }
    }

    fn formant_vowel(sample_rate: f32, len: usize, f0: f32) -> Vec<f32> {
        let formants = [
            (700.0f32, 130.0f32, 1.0f32),
            (1220.0, 160.0, 0.7),
            (2600.0, 200.0, 0.4),
        ];
        (0..len)
            .map(|i| {
                let t = i as f32 / sample_rate;
                let mut value = 0.0;
                for h in 1..200 {
                    let freq = f0 * h as f32;
                    if freq > 8000.0 {
                        break;
                    }
                    let mut amplitude = 0.0;
                    for &(formant, bandwidth, gain) in &formants {
                        amplitude += gain * (-((freq - formant) / bandwidth).powi(2)).exp();
                    }
                    value += amplitude * (2.0 * PI * freq * t + (h as f32 * 1.7).sin()).sin();
                }
                value * 0.08
            })
            .collect()
    }

    #[test]
    fn tracks_low_breathy_notes() {
        let sample_rate = 48_000.0;
        for f0 in [55.0f32, 60.0, 75.0, 95.0] {
            let clean = formant_vowel(sample_rate, 48_000, f0);
            let mut state = 0x1234_5678u32;
            let mut input = clean;
            for sample in &mut input {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (state as f32 / u32::MAX as f32 - 0.5) * 0.01;
                *sample += noise;
            }
            let mut stage = PsolaPitch::new(sample_rate, 2048);
            stage.set_params(11.0, 5.0);
            for chunk in input.chunks_mut(480) {
                stage.process(chunk);
            }
            let mut voiced: Vec<f32> = stage
                .f0_raw
                .iter()
                .copied()
                .filter(|value| *value > 0.0)
                .collect();
            assert!(!voiced.is_empty(), "f0 = {f0}: no voiced frames");
            voiced.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let median = voiced[voiced.len() / 2];
            assert!(
                (median - f0).abs() / f0 < 0.05,
                "f0 = {f0}, median estimate = {median}"
            );
        }
    }

    #[test]
    fn tracks_formant_vowels_including_high_notes() {
        let sample_rate = 48_000.0;
        for f0 in [120.0f32, 220.0, 350.0, 450.0, 600.0, 800.0] {
            let mut input = formant_vowel(sample_rate, 48_000, f0);
            let mut stage = PsolaPitch::new(sample_rate, 2048);
            stage.set_params(11.0, 5.0);
            for chunk in input.chunks_mut(480) {
                stage.process(chunk);
            }
            let mut voiced: Vec<f32> = stage
                .f0_raw
                .iter()
                .copied()
                .filter(|value| *value > 0.0)
                .collect();
            assert!(!voiced.is_empty(), "f0 = {f0}: no voiced frames");
            voiced.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let median = voiced[voiced.len() / 2];
            assert!(
                (median - f0).abs() / f0 < 0.03,
                "f0 = {f0}, median estimate = {median}"
            );
        }
    }

    #[test]
    fn loud_transient_recovers_without_dropout() {
        let sample_rate = 48_000.0;
        let mut stage = PsolaPitch::new(sample_rate, 2048);
        stage.set_params(11.0, 5.0);
        let mut input: Vec<f32> = (0..48_000)
            .map(|i| 0.1 * (2.0 * PI * 220.0 * i as f32 / sample_rate).sin())
            .collect();
        // Clipped bursts must not reset the grain FIFO and insert silence.
        for sample in &mut input[12_000..12_100] {
            *sample = 1.0;
        }
        for sample in &mut input[30_000..30_100] {
            *sample = 0.8;
        }
        let output = process_blocks(&mut stage, &input, 480);
        assert!(output.iter().all(|x| x.is_finite()));
        let min_rms = output
            .chunks(480)
            .skip(20)
            .take(80)
            .map(|window| (window.iter().map(|x| x * x).sum::<f32>() / window.len() as f32).sqrt())
            .fold(f32::INFINITY, f32::min);
        assert!(
            min_rms > 0.02,
            "dropout detected: min window RMS = {min_rms}"
        );
        let tail_energy: f32 = output[40_000..].iter().map(|x| x.abs()).sum();
        assert!(tail_energy > 0.1, "tail energy = {tail_energy}");
    }

    #[test]
    fn unvoiced_tail_reuses_last_voiced_period() {
        let sample_rate = 48_000.0;
        let mut stage = PsolaPitch::new(sample_rate, 2048);
        let hop = stage.hop();
        let voiced_f0 = 200.0f32;
        let mut raw = vec![0.0f32; 36];
        raw[..6].fill(voiced_f0);
        stage.f0_base = 0;
        stage.next_f0_frame = raw.len() as u64;
        stage.f0_confidence = raw
            .iter()
            .map(|value| if *value > 0.0 { 0.01 } else { 1.0 })
            .collect();
        stage.f0_raw = raw;

        let near_tail = 15.0 * hop as f64;
        let (period, voiced) = stage.period_at(near_tail).unwrap();
        assert!(!voiced, "tail should be unvoiced");
        assert!(
            (period - sample_rate / voiced_f0).abs() < 1e-3,
            "near tail period = {period}"
        );

        let long_silence = 33.0 * hop as f64;
        let (fallback, voiced) = stage.period_at(long_silence).unwrap();
        assert!(!voiced);
        assert!(
            (fallback - stage.max_period() * 0.5).abs() < 1e-3,
            "long silence fallback = {fallback}"
        );
    }

    #[test]
    fn steady_voiced_tone_has_stable_level() {
        let sample_rate = 48_000.0;
        let mut stage = PsolaPitch::new(sample_rate, 2048);
        stage.set_params(11.0, 5.0);
        let input = formant_vowel(sample_rate, 48_000, 220.0);
        let output = process_blocks(&mut stage, &input, 480);
        let skip = stage.latency_samples() + 4_800;
        let windows: Vec<f32> = output[skip..]
            .chunks(480)
            .map(|window| (window.iter().map(|x| x * x).sum::<f32>() / window.len() as f32).sqrt())
            .collect();
        let mean = windows.iter().sum::<f32>() / windows.len() as f32;
        assert!(mean > 0.01, "mean RMS = {mean}");
        for window in &windows {
            assert!(
                (*window - mean).abs() < mean * 0.2,
                "unstable grain level: window = {window}, mean = {mean}"
            );
        }
    }
}

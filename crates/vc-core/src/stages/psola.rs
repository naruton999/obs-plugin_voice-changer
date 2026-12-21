use std::collections::VecDeque;
use std::f32::consts::PI;

use crate::stages::DspStage;

/// F0 analysis window (40 ms) and hop (10 ms).
const F0_FRAME_SECONDS: f32 = 0.040;
const F0_HOP_SECONDS: f32 = 0.010;
const MIN_F0: f32 = 50.0;
const MAX_F0: f32 = 1_000.0;
const VOICING_THRESHOLD: f32 = 0.45;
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

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn lowpass(sample_rate: f32, cutoff: f32) -> Self {
        let w0 = 2.0 * PI * cutoff / sample_rate;
        let cos = w0.cos();
        let sin = w0.sin();
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 - cos) * 0.5 / a0,
            b1: (1.0 - cos) / a0,
            b2: (1.0 - cos) * 0.5 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        if self.z1.abs() < 1e-30 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-30 {
            self.z2 = 0.0;
        }
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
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

    low1: Biquad,
    low2: Biquad,

    history: Vec<f32>,
    low_history: Vec<f32>,
    history_base: u64,
    history_keep: usize,
    history_cap: usize,
    input_len: u64,

    f0_raw: Vec<f32>,
    /// Scratch buffer for normalized autocorrelation per lag (allocated in `new`).
    corr: Vec<f32>,
    f0_base: u64,
    next_f0_frame: u64,

    marks: VecDeque<u64>,
    next_mark: f64,
    last_mark: Option<u64>,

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
            low1: Biquad::lowpass(sample_rate, 500.0),
            low2: Biquad::lowpass(sample_rate, 500.0),
            history: Vec::with_capacity(history_cap),
            low_history: Vec::with_capacity(history_cap),
            history_base: 0,
            history_keep,
            history_cap,
            input_len: 0,
            f0_raw: Vec::with_capacity(F0_CAPACITY),
            corr: vec![0.0; max_lag + 3],
            f0_base: 0,
            next_f0_frame: 0,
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
        self.low1.reset();
        self.low2.reset();
        self.history.clear();
        self.low_history.clear();
        self.history_base = 0;
        self.input_len = 0;
        self.f0_raw.clear();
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
        let base = position.floor();
        let fraction = (position - base) as f32;
        let base = base as u64;
        let first = self.history_get(base);
        let second = self.history_get(base + 1);
        first * (1.0 - fraction) + second * fraction
    }

    fn estimate_f0(&mut self, start: u64) -> f32 {
        let frame_len = self.frame_len();
        let primary_min = ((self.sample_rate / 400.0).round() as usize).max(2);
        let primary_max = ((self.sample_rate / 70.0).round() as usize).min(frame_len / 2);
        let wide_min = ((self.sample_rate / MAX_F0).round() as usize).max(2);
        let wide_max = ((self.sample_rate / MIN_F0).round() as usize).min(frame_len / 2);
        if start < self.history_base || wide_min >= wide_max {
            return 0.0;
        }
        let local = (start - self.history_base) as usize;
        if local + frame_len > self.low_history.len() {
            return 0.0;
        }
        let frame = &self.low_history[local..local + frame_len];
        let mean = frame.iter().sum::<f32>() / frame_len as f32;
        let mut energy = 0.0f64;
        for value in frame {
            let centered = *value as f64 - mean as f64;
            energy += centered * centered;
        }
        if energy < 1e-4 {
            return 0.0;
        }

        // Keep the v0.1.0 primary range (70-400 Hz) so ordinary speech gets
        // the same stable period as before.
        let mut best_corr = 0.0f64;
        let mut best_lag = 0usize;
        for (lag, slot) in self
            .corr
            .iter_mut()
            .enumerate()
            .take(primary_max + 1)
            .skip(primary_min)
        {
            let value = normalized_corr(frame, lag, mean).clamp(0.0, 1.0) as f32;
            *slot = value;
            if value as f64 > best_corr {
                best_corr = value as f64;
                best_lag = lag;
            }
        }
        if best_corr > VOICING_THRESHOLD as f64 && best_lag > 0 {
            // Autocorrelation has near-equal peaks at multiples of the true
            // period. Prefer the shortest strong local peak so high notes do
            // not lock onto 2T/3T/4T and wobble between octaves/subharmonics.
            let threshold = (best_corr - 0.005).max(VOICING_THRESHOLD as f64);
            for lag in primary_min..=primary_max {
                let current = self.corr[lag] as f64;
                let left = if lag > primary_min {
                    self.corr[lag - 1] as f64
                } else {
                    f64::NEG_INFINITY
                };
                let right = if lag < primary_max {
                    self.corr[lag + 1] as f64
                } else {
                    f64::NEG_INFINITY
                };
                if current >= threshold && current > left && current >= right {
                    best_lag = lag;
                    break;
                }
            }
        }
        if best_corr > VOICING_THRESHOLD as f64 && best_lag > 0 {
            // A small subharmonic (half-frequency/period-doubling) component
            // can make the 2T peak slightly stronger than T. Walk the selected
            // lag down by integer factors when the shorter peak is still a
            // strong local maximum, so the fundamental period wins without
            // letting arbitrary short-lag peaks hijack the estimate.
            let mut changed = true;
            while changed {
                changed = false;
                for factor in 2..=4usize {
                    if best_lag < factor * primary_min {
                        continue;
                    }
                    let target = best_lag / factor;
                    let lo = target.saturating_sub(2).max(primary_min);
                    let hi = (target + 2).min(primary_max);
                    let mut candidate = 0usize;
                    let mut candidate_corr = 0.0f64;
                    for lag in lo..=hi {
                        let current = self.corr[lag] as f64;
                        let left = if lag > primary_min {
                            self.corr[lag - 1] as f64
                        } else {
                            f64::NEG_INFINITY
                        };
                        let right = if lag < primary_max {
                            self.corr[lag + 1] as f64
                        } else {
                            f64::NEG_INFINITY
                        };
                        if current > left && current >= right && current > candidate_corr {
                            candidate = lag;
                            candidate_corr = current;
                        }
                    }
                    if candidate > 0 && candidate_corr >= best_corr * 0.93 {
                        best_lag = candidate;
                        best_corr = candidate_corr;
                        changed = true;
                        break;
                    }
                }
            }
        }
        if best_corr > VOICING_THRESHOLD as f64 && best_lag > 0 {
            let half = best_lag / 2;
            if half >= primary_min && normalized_corr(frame, half, mean) > best_corr + 1e-3 {
                best_lag = half;
            }
        }

        // High notes (>400 Hz): check shorter lags only when the primary
        // range is voiced, and only accept a genuine local peak close to the
        // primary maximum. This extends the range without letting ordinary
        // waveforms pick a spurious short lag.
        if best_corr > 0.8 && best_lag > 0 && wide_min < primary_min {
            if wide_min > 0 {
                let left = normalized_corr(frame, wide_min - 1, mean).clamp(0.0, 1.0) as f32;
                self.corr[wide_min - 1] = left;
            }
            for (lag, slot) in self
                .corr
                .iter_mut()
                .enumerate()
                .take(primary_min)
                .skip(wide_min)
            {
                *slot = normalized_corr(frame, lag, mean).clamp(0.0, 1.0) as f32;
            }
            let high_threshold = best_corr - 0.005;
            for lag in wide_min..primary_min {
                let current = self.corr[lag] as f64;
                let left = self.corr[lag - 1] as f64;
                let right = self.corr[lag + 1] as f64;
                if current >= high_threshold
                    && current > left
                    && current >= right
                    && current > VOICING_THRESHOLD as f64
                {
                    return self.sample_rate / lag as f32;
                }
            }
        }

        // Low notes (<70 Hz): only fall back to longer lags when the primary
        // best lag is already near the range edge and the longer lag is
        // clearly stronger.
        if best_corr > VOICING_THRESHOLD as f64
            && best_lag as f64 > primary_max as f64 * 0.75
            && primary_max < wide_max
        {
            let mut low_best_corr = 0.0f64;
            let mut low_best_lag = 0usize;
            for (lag, slot) in self
                .corr
                .iter_mut()
                .enumerate()
                .take(wide_max + 1)
                .skip(primary_max + 1)
            {
                let value = normalized_corr(frame, lag, mean).clamp(0.0, 1.0) as f32;
                *slot = value;
                if value as f64 > low_best_corr {
                    low_best_corr = value as f64;
                    low_best_lag = lag;
                }
            }
            if low_best_corr > (best_corr + 0.05).max(VOICING_THRESHOLD as f64) && low_best_lag > 0
            {
                return self.sample_rate / low_best_lag as f32;
            }
        }

        if best_corr > VOICING_THRESHOLD as f64 && best_lag > 0 {
            return self.sample_rate / best_lag as f32;
        }
        0.0
    }

    fn compute_f0(&mut self) {
        let hop = self.hop();
        let frame_len = self.frame_len();
        while (self.next_f0_frame as usize * hop + frame_len) as u64 <= self.input_len {
            let start = self.next_f0_frame * hop as u64;
            let f0 = self.estimate_f0(start);
            self.f0_raw.push(f0);
            self.next_f0_frame += 1;
            if self.f0_raw.len() > F0_CAPACITY {
                let drop = self.f0_raw.len() - F0_CAPACITY / 2;
                self.f0_raw.drain(..drop);
                self.f0_base += drop as u64;
            }
        }
    }

    fn smoothed_f0(&self, position: f64) -> Option<f32> {
        if position < 0.0 {
            return Some(0.0);
        }
        let hop = self.hop() as f64;
        let frame = (position / hop) as u64;
        if frame + 2 >= self.next_f0_frame || frame < self.f0_base {
            return None;
        }
        let lo = frame.saturating_sub(2).max(self.f0_base);
        let hi = (frame + 2).min(self.next_f0_frame - 1);
        let mut values: Vec<f32> = self.f0_raw
            [(lo - self.f0_base) as usize..=(hi - self.f0_base) as usize]
            .iter()
            .copied()
            .filter(|f| *f > 0.0)
            .collect();
        if values.len() < 2 {
            return Some(0.0);
        }
        values.sort_by(|a, b| a.partial_cmp(b).unwrap());
        Some(values[values.len() / 2])
    }

    fn generate_marks(&mut self) {
        while let Some(f0) = self.smoothed_f0(self.next_mark) {
            if self.next_mark >= self.input_len as f64 {
                break;
            }
            let period = if f0 > 0.0 {
                (self.sample_rate / f0)
                    .clamp(MIN_PERIOD_SECONDS * self.sample_rate, self.max_period())
            } else {
                self.max_period() * 0.5
            };
            self.marks.push_back(self.next_mark as u64);
            self.next_mark += period as f64;
            if self.marks.len() > MARK_CAPACITY {
                self.marks.pop_front();
            }
        }
    }

    fn push_acc(&mut self, index: usize, sample: f32, window: f32) {
        while self.acc.len() <= index {
            self.acc.push_back(0.0);
        }
        while self.weight.len() <= index {
            self.weight.push_back(0.0);
        }
        self.acc[index] += sample * window;
        self.weight[index] += window * window;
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
        let max_grain_half = self.max_period() as f64 / formant_ratio;

        while self.output_pos + max_grain_half < self.input_len as f64 {
            let Some(f0) = self.smoothed_f0(self.output_pos) else {
                break;
            };
            let input_period = if f0 > 0.0 {
                (self.sample_rate / f0)
                    .clamp(MIN_PERIOD_SECONDS * self.sample_rate, self.max_period())
            } else {
                self.max_period() * 0.5
            };
            let output_period = (input_period as f64 / pitch_ratio).max(8.0);

            while let Some(&front) = self.marks.front() {
                if (front as f64) < self.output_pos {
                    self.last_mark = Some(front);
                    self.marks.pop_front();
                } else {
                    break;
                }
            }
            let next = self.marks.front().copied();
            let mark = match (self.last_mark, next) {
                (Some(last), Some(next)) => {
                    if (self.output_pos - last as f64).abs()
                        <= (next as f64 - self.output_pos).abs()
                    {
                        last
                    } else {
                        next
                    }
                }
                (Some(last), None) => last,
                (None, Some(next)) => next,
                (None, None) => break,
            };

            let out_len = ((2.0 * input_period as f64) / formant_ratio)
                .round()
                .max(2.0) as usize;
            let source_span = out_len as f64 * formant_ratio;
            let source_start = mark as f64 - source_span * 0.5;
            let dest_start = self.output_pos - out_len as f64 * 0.5;
            for i in 0..out_len {
                let source = source_start + i as f64 * formant_ratio;
                if source < 0.0 || source >= self.input_len as f64 {
                    continue;
                }
                let dest = dest_start + i as f64;
                if dest < 0.0 {
                    continue;
                }
                let dest_abs = dest.round() as u64;
                if dest_abs < self.acc_base {
                    continue;
                }
                let index = (dest_abs - self.acc_base) as usize;
                if index >= ACC_CAPACITY {
                    continue;
                }
                let window = 0.5
                    - 0.5 * (2.0 * PI * i as f32 / (out_len.saturating_sub(1)).max(1) as f32).cos();
                let sample = self.history_at(source);
                self.push_acc(index, sample, window);
            }

            self.output_pos += output_period;
            self.flush_until(self.output_pos - max_grain_half - 1.0);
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
                self.low_history.drain(..drop);
                self.history_base += drop as u64;
            }
        }
        for &sample in buf.iter() {
            self.history.push(sample);
            let low = self.low2.process(self.low1.process(sample));
            self.low_history.push(low);
        }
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

fn normalized_corr(frame: &[f32], lag: usize, mean: f32) -> f64 {
    let mut dot = 0.0f64;
    let mut e1 = 0.0f64;
    let mut e2 = 0.0f64;
    for i in 0..frame.len() - lag {
        let a = frame[i] as f64 - mean as f64;
        let b = frame[i + lag] as f64 - mean as f64;
        dot += a * b;
        e1 += a * a;
        e2 += b * b;
    }
    dot / ((e1 * e2).sqrt() + 1e-12)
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
        for f0 in [80.0f32, 120.0, 220.0, 350.0, 450.0, 600.0, 800.0, 1_000.0] {
            let signal = harmonic_signal(sample_rate, 8_192, f0);
            let mut stage = PsolaPitch::new(sample_rate, 2048);
            stage.history = signal.clone();
            stage.low_history = signal;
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
    fn prefers_fundamental_over_longer_period_multiples() {
        let sample_rate = 48_000.0;
        for f0 in [210.0f32, 250.0, 290.0, 330.0] {
            let signal: Vec<f32> = (0..8_192)
                .map(|i| 0.1 * (2.0 * PI * f0 * i as f32 / sample_rate).sin())
                .collect();
            let mut stage = PsolaPitch::new(sample_rate, 2048);
            stage.history = signal.clone();
            stage.low_history = signal;
            stage.input_len = stage.history.len() as u64;
            let estimated = stage.estimate_f0(0);
            assert!(
                (estimated - f0).abs() / f0 < 0.03,
                "f0 = {f0}, estimated = {estimated}"
            );
        }
    }

    #[test]
    fn prefers_fundamental_with_subharmonic_component() {
        let sample_rate = 48_000.0;
        for f0 in [148.0f32, 200.0, 290.0] {
            let signal: Vec<f32> = (0..8_192)
                .map(|i| {
                    let t = i as f32 / sample_rate;
                    let base = (2.0 * PI * f0 * t).sin()
                        + 0.5 * (2.0 * PI * 2.0 * f0 * t + 0.7).sin()
                        + (1.0 / 3.0) * (2.0 * PI * 3.0 * f0 * t + 1.4).sin();
                    let subharmonic = 0.1 * (2.0 * PI * (f0 * 0.5) * t + 0.3).sin();
                    0.06 * (base + subharmonic)
                })
                .collect();
            let mut stage = PsolaPitch::new(sample_rate, 2048);
            stage.history = signal.clone();
            stage.low_history = signal;
            stage.input_len = stage.history.len() as u64;
            let estimated = stage.estimate_f0(0);
            assert!(
                (estimated - f0).abs() / f0 < 0.03,
                "f0 = {f0}, estimated = {estimated}"
            );
        }
    }

    #[test]
    fn weak_fundamental_with_strong_second_harmonic_keeps_fundamental() {
        let sample_rate = 48_000.0;
        let f0 = 148.0f32;
        let signal: Vec<f32> = (0..8_192)
            .map(|i| {
                let t = i as f32 / sample_rate;
                let mut value = 0.1 * (2.0 * PI * f0 * t).sin();
                for harmonic in 2..=8 {
                    value += (2.0 * PI * f0 * harmonic as f32 * t + harmonic as f32 * 0.7).sin()
                        / harmonic as f32;
                }
                0.06 * value
            })
            .collect();
        let mut stage = PsolaPitch::new(sample_rate, 2048);
        stage.history = signal.clone();
        stage.low_history = signal;
        stage.input_len = stage.history.len() as u64;
        let estimated = stage.estimate_f0(0);
        assert!(
            (estimated - f0).abs() / f0 < 0.03,
            "f0 = {f0}, estimated = {estimated}"
        );
    }

    #[test]
    fn steady_high_tone_has_stable_level() {
        let sample_rate = 48_000.0;
        let mut stage = PsolaPitch::new(sample_rate, 2048);
        stage.set_params(11.0, 5.0);
        let input: Vec<f32> = (0..48_000)
            .map(|i| 0.1 * (2.0 * PI * 290.0 * i as f32 / sample_rate).sin())
            .collect();
        let output = process_blocks(&mut stage, &input, 480);
        let skip = stage.latency_samples() + 4_800;
        let windows: Vec<f32> = output[skip..]
            .chunks(480)
            .map(|window| (window.iter().map(|x| x * x).sum::<f32>() / window.len() as f32).sqrt())
            .collect();
        let mean = windows.iter().sum::<f32>() / windows.len() as f32;
        let min = windows.iter().copied().fold(f32::INFINITY, f32::min);
        let max = windows.iter().copied().fold(0.0f32, f32::max);
        assert!(mean > 0.01, "mean RMS = {mean}");
        assert!(
            max / min < 1.35,
            "unstable high tone level: min = {min}, max = {max}, mean = {mean}"
        );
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
                (median - f0).abs() / f0 < 0.05,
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

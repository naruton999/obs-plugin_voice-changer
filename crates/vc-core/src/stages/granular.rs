//! Pitch-synchronous granular engine modelled on the reference granular profile.
//!
//! The original plugin uses a 200 Hz low-passed 96-band comb analyser updated
//! every 1 ms, then records 1.5-period grains from a fixed 1800-sample history
//! ring and replays them at `formant_ratio` every target pitch period. The
//! output is the unnormalised sum of 16 independent grain voices followed by
//! reference profile's `Vol=0.5` gain (1.25) and 0.9/1.1 soft-clip.

use std::f32::consts::PI;

use crate::stages::DspStage;

/// Fixed history ring length used by the reference engine (`0x708`).
const HISTORY_LEN: usize = 1800;
/// Maximum number of samples in one recorded grain.
const GRAIN_MAX: usize = 2048;
/// Number of overlapping grain playback voices in the reference engine.
const VOICE_COUNT: usize = 16;
/// The reference analyser ring is fixed at 0x4000 samples.
const ANALYSER_RING_LEN: usize = 16_384;
const ANALYSER_RING_MASK: usize = ANALYSER_RING_LEN - 1;
/// Half-semitone comb filter bank used by the reference detector (MIDI 38..85.5).
const BAND_COUNT: usize = 96;
/// Extra low bands (one octave, MIDI 26..38) used only as a fallback so
/// voices below the reference 73 Hz floor (for example 60 Hz test tones) still
/// pitch shift instead of falling through to the fixed 2 ms grain fallback.
const LOW_BAND_COUNT: usize = 24;
const BAND_OFFSET: usize = LOW_BAND_COUNT;
const TOTAL_BANDS: usize = BAND_COUNT + LOW_BAND_COUNT;
const LOW_BAND_MIDI: f32 = 26.0;
const ORIGINAL_BAND_MIDI: f32 = 38.0;
const LOW_NOTE_THRESHOLD: f32 = 39.5;
/// The reference profile's output gain is `Vol * 2.5`; it stores
/// `Vol = 0.5`, so the post-engine gain is 1.25.
const OUTPUT_GAIN: f32 = 1.25;
/// Control-rate pitch detection interval (1 ms).
const CONTROL_SECONDS: f32 = 0.001;
/// Processing latency of the reference grain engine at 48 kHz. The engine delays
/// an impulse by 1896 samples, so scale the same duration for other rates.
const LATENCY_SECONDS: f32 = 0.0395;

/// Latency used by both the stage and the UI estimate.
pub(crate) fn granular_latency_samples_for(sample_rate: f32) -> usize {
    let sample_rate = if sample_rate.is_finite() && sample_rate > 0.0 {
        sample_rate
    } else {
        48_000.0
    };
    ((LATENCY_SECONDS * sample_rate).round() as usize).max(1)
}

/// 2-pole low-pass filter matching the reference 200 Hz analyser pre-filter.
#[derive(Clone, Copy, Default)]
struct LowPass200 {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl LowPass200 {
    fn new(sample_rate: f32) -> Self {
        let w0 = 2.0 * PI * 200.0 / sample_rate;
        let sin_w0 = w0.sin();
        let cos_w0 = w0.cos();
        let alpha = sin_w0 * 0.5;
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 - cos_w0) * 0.5 / a0,
            b1: (1.0 - cos_w0) / a0,
            b2: (1.0 - cos_w0) * 0.5 / a0,
            a1: -2.0 * cos_w0 / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let mut y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        if y.is_nan() {
            y = 0.0;
        }
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    fn reset(&mut self) {
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.y1 = 0.0;
        self.y2 = 0.0;
    }
}

/// Pitch-synchronous granular pitch shifter with grain-resampled formants.
///
/// The grains are not resampled for pitch; the output pitch is set by the
/// grain trigger spacing. Formants are shifted by resampling each grain,
/// which avoids the separate STFT formant stage and its second spectral layer.
pub(crate) struct GranularPitch {
    sample_rate: f32,
    semitones: f32,
    formant_semitones: f32,

    // --- Analysis ---
    lowpass: LowPass200,
    analyser_ring: [f32; ANALYSER_RING_LEN],
    analyser_pos: usize,
    band_delay: [usize; TOTAL_BANDS],
    band_frac: [f32; TOTAL_BANDS],
    band_energy: [f32; TOTAL_BANDS],
    energy_coef: f32,

    control_interval: f32,
    control_accum: f32,
    det_last: f32,
    det_note_internal: f32,
    last_idx: i32,
    last_idx_low: i32,
    voiced: bool,

    // --- Grain engine ---
    history: [f32; HISTORY_LEN],
    history_pos: usize,
    voice_buffers: Vec<[f32; GRAIN_MAX]>,
    vlen: [usize; VOICE_COUNT],
    vtarget: [f32; VOICE_COUNT],
    vdet: [f32; VOICE_COUNT],
    vdur: [f32; VOICE_COUNT],
    vfade: [f32; VOICE_COUNT],
    vfadeoutstart: [f32; VOICE_COUNT],
    vstart: [f32; VOICE_COUNT],
    gen_state: [i32; 2],
    gen_pos: [f32; 2],
    gen_slot: [usize; 2],
    completed_slot: usize,
    playback_map: [i32; VOICE_COUNT],
    playback_phase: [f32; VOICE_COUNT],

    pitch_counter: f32,
    trigger_interval: f32,
    formant_ratio: f32,
    playback_speed: f32,
    detected_note: f32,
    target_note: f32,
    latency: usize,
}

#[derive(Clone, Copy)]
struct DetectorOutcome {
    passed: bool,
    midi_note: f32,
    new_last_idx: i32,
    voiced: bool,
    min_energy: f32,
    average: f32,
}

impl GranularPitch {
    pub(crate) fn new(sample_rate: f32, max_block_size: usize) -> Self {
        assert!(
            sample_rate.is_finite() && sample_rate > 0.0,
            "sample_rate must be finite and positive"
        );
        assert!(max_block_size > 0, "max_block_size must be positive");

        let mut band_delay = [0usize; TOTAL_BANDS];
        let mut band_frac = [0.0f32; TOTAL_BANDS];
        let original_base = 440.0_f64 * 2.0_f64.powf(-2.583_333_253_860_473_6);
        let extended_base = original_base * 0.5;
        for index in 0..TOTAL_BANDS {
            let freq = extended_base * 2.0_f64.powf(index as f64 / 24.0);
            let delay = sample_rate as f64 / freq;
            let integer = delay.trunc();
            band_delay[index] = integer as usize;
            band_frac[index] = (delay - integer) as f32;
        }
        let energy_coef = 10.0_f64.powf(0.1_f64.ln() / (sample_rate as f64 * 0.13)) as f32;

        let mut stage = Self {
            sample_rate,
            semitones: 0.0,
            formant_semitones: 0.0,
            lowpass: LowPass200::new(sample_rate),
            analyser_ring: [0.0; ANALYSER_RING_LEN],
            analyser_pos: 0,
            band_delay,
            band_frac,
            band_energy: [0.0; TOTAL_BANDS],
            energy_coef,
            control_interval: sample_rate * CONTROL_SECONDS,
            control_accum: 0.0,
            det_last: 40.0,
            det_note_internal: 40.0,
            last_idx: 0,
            last_idx_low: 0,
            voiced: false,
            history: [0.0; HISTORY_LEN],
            history_pos: 0,
            voice_buffers: vec![[0.0f32; GRAIN_MAX]; VOICE_COUNT],
            vlen: [0; VOICE_COUNT],
            vtarget: [0.0; VOICE_COUNT],
            vdet: [0.0; VOICE_COUNT],
            vdur: [0.0; VOICE_COUNT],
            vfade: [0.0; VOICE_COUNT],
            vfadeoutstart: [0.0; VOICE_COUNT],
            vstart: [0.0; VOICE_COUNT],
            gen_state: [0; 2],
            gen_pos: [0.0; 2],
            gen_slot: [0, 1],
            completed_slot: 1,
            playback_map: [-1; VOICE_COUNT],
            playback_phase: [-1.0; VOICE_COUNT],
            pitch_counter: 0.0,
            trigger_interval: 88.2,
            formant_ratio: 1.0,
            playback_speed: 1.0,
            detected_note: 60.0,
            target_note: 60.0,
            latency: granular_latency_samples_for(sample_rate),
        };
        stage.reset();
        stage
    }

    pub(crate) fn set_params(&mut self, semitones: f32, formant_semitones: f32) {
        self.semitones = sanitize(semitones);
        self.formant_semitones = sanitize(formant_semitones).clamp(-12.0, 12.0);
        self.formant_ratio = 2.0_f64.powf(self.formant_semitones as f64 / 12.0) as f32;
        self.playback_speed = self.formant_ratio;
    }

    pub(crate) fn reset(&mut self) {
        self.lowpass.reset();
        self.analyser_ring.fill(0.0);
        self.analyser_pos = 0;
        self.band_energy.fill(0.0);
        self.control_accum = 0.0;
        self.det_last = 40.0;
        self.det_note_internal = 40.0;
        self.last_idx = 0;
        self.last_idx_low = 0;
        self.voiced = false;

        self.history.fill(0.0);
        self.history_pos = 0;
        for buffer in &mut self.voice_buffers {
            buffer.fill(0.0);
        }
        for index in 0..VOICE_COUNT {
            self.vlen[index] = 100 + index;
            self.vtarget[index] = 60.0;
            self.vdet[index] = 0.0;
            self.vdur[index] = 0.0;
            self.vfade[index] = 88.2;
            self.vfadeoutstart[index] = 10.0;
            self.vstart[index] = 0.0;
            self.playback_map[index] = -1;
            self.playback_phase[index] = -1.0;
        }
        self.gen_state = [2, -1];
        self.gen_pos = [0.0, 0.0];
        self.gen_slot = [0, 1];
        self.completed_slot = 1;
        self.pitch_counter = 0.0;
        self.trigger_interval = 88.2;
        self.playback_speed = self.formant_ratio;
        self.detected_note = 60.0;
        self.target_note = 60.0;
    }

    pub(crate) fn latency_samples(&self) -> usize {
        self.latency
    }

    fn analyze_sample(&mut self, input: f32) {
        let y = self.lowpass.process(input);
        self.analyser_ring[self.analyser_pos] = y;
        let current = self.analyser_pos;
        self.analyser_pos = (self.analyser_pos + 1) & ANALYSER_RING_MASK;

        for index in 0..TOTAL_BANDS {
            let delayed = current.wrapping_sub(self.band_delay[index]) & ANALYSER_RING_MASK;
            let delayed_previous = delayed.wrapping_sub(1) & ANALYSER_RING_MASK;
            let interpolated = (self.analyser_ring[delayed_previous] - self.analyser_ring[delayed])
                * self.band_frac[index]
                + self.analyser_ring[delayed];
            let residual = (y - interpolated).abs();
            self.band_energy[index] = (self.band_energy[index] + residual) * self.energy_coef;
        }
    }

    fn run_detector(
        &self,
        offset: usize,
        count: usize,
        base_midi: f32,
        previous_last_idx: i32,
    ) -> DetectorOutcome {
        const ROWS: [[i32; 4]; 10] = [
            [83, 59, 45, 35],
            [80, 56, 42, 32],
            [76, 52, 38, 28],
            [72, 48, 34, 24],
            [67, 43, 29, 19],
            [62, 38, 24, 14],
            [56, 32, 18, 8],
            [48, 24, 10, 0],
            [38, 14, 0, -10],
            [24, 0, -14, -24],
        ];

        let bands = &self.band_energy[offset..offset + count];
        let limit = count as i32;
        let mut min_energy = 1e10f32;
        let mut min_index = 2i32;
        let mut sum = 0.0f32;
        for (index, &energy) in bands.iter().enumerate().take(count - 1).skip(1) {
            sum += energy;
            if energy < min_energy {
                min_energy = energy;
                min_index = index as i32;
            }
        }
        let average = sum * (1.0 / (count as f32 - 2.0));

        for row in ROWS {
            let mut partial_sum = 0.0f32;
            let mut count_nonzero = 0i32;
            let mut last_index = 0i32;
            for band_offset in row {
                let index = min_index + band_offset;
                last_index = index;
                if index <= 0 || index >= limit - 1 {
                    break;
                }
                if band_offset != 0 {
                    partial_sum += bands[index as usize];
                    count_nonzero += 1;
                }
            }
            if count_nonzero == 0 {
                continue;
            }
            let partial_average = partial_sum / count_nonzero as f32;
            let accept = if previous_last_idx > 0 && (last_index - previous_last_idx).abs() < 0x30 {
                average - partial_average > 0.0
            } else {
                let lhs = average - partial_average;
                let rhs = (average - min_energy) * 0.85;
                lhs > rhs
            };
            if accept {
                min_index = (min_index + row[0]).clamp(1, limit - 2);
                min_energy = bands[min_index as usize];
                break;
            }
        }

        while min_index < limit - 1 && min_energy > bands[(min_index + 1) as usize] {
            min_index += 1;
            min_energy = bands[min_index as usize];
        }
        while min_index > 1 && min_energy > bands[(min_index - 1) as usize] {
            min_index -= 1;
            min_energy = bands[min_index as usize];
        }

        if !(min_index > 1
            && min_index < limit - 2
            && min_energy <= average * 0.6
            && average >= 0.0001)
        {
            return DetectorOutcome {
                passed: false,
                midi_note: 0.0,
                new_last_idx: -1,
                voiced: false,
                min_energy,
                average,
            };
        }

        let voiced = !(min_energy > average * 0.3 || average < 0.01);
        let energy_left = bands[(min_index - 1) as usize] - min_energy;
        let energy_right = bands[(min_index + 1) as usize] - min_energy;
        let mut ratio = 1.0f32;
        if energy_right < energy_left {
            ratio = (energy_left - energy_right) / energy_left + 1.0;
        }
        if energy_left < energy_right {
            ratio = 1.0 - (energy_right - energy_left) / energy_right;
        }
        let fraction = ratio * 0.25;
        let adjusted = if ratio >= 1.0 { 2.0 - ratio } else { ratio };
        let midi_note =
            base_midi + min_index as f32 * 0.5 + ((fraction - 0.0024) - adjusted * 0.0053) - 0.25;

        DetectorOutcome {
            passed: true,
            midi_note,
            new_last_idx: min_index,
            voiced,
            min_energy,
            average,
        }
    }

    fn detect_note(&mut self) -> f32 {
        let original =
            self.run_detector(BAND_OFFSET, BAND_COUNT, ORIGINAL_BAND_MIDI, self.last_idx);
        let mut selected = original;
        let mut use_low = false;
        if !original.passed || original.midi_note < LOW_NOTE_THRESHOLD {
            let low = self.run_detector(0, TOTAL_BANDS, LOW_BAND_MIDI, self.last_idx_low);
            if low.passed
                && low.midi_note < LOW_NOTE_THRESHOLD
                && low.min_energy <= low.average * 0.1
            {
                selected = low;
                use_low = true;
            }
        }

        if use_low {
            self.last_idx_low = selected.new_last_idx;
            self.last_idx = -1;
        } else {
            self.last_idx = selected.new_last_idx;
            self.last_idx_low = -1;
        }

        if !selected.passed {
            self.voiced = false;
            return self.det_last + 38.0;
        }

        self.voiced = selected.voiced;
        let note_internal = selected.midi_note - ORIGINAL_BAND_MIDI;
        self.det_note_internal = note_internal;
        self.det_last += (note_internal - self.det_last) * 0.1;
        self.det_last + 38.0
    }

    fn process_engine_sample(&mut self, input: f32) -> f32 {
        let old_sample = self.history[self.history_pos];
        self.history[self.history_pos] = input;
        self.history_pos += 1;
        if self.history_pos >= HISTORY_LEN {
            self.history_pos = 0;
        }

        // The pitch mode flag is 1, so grain playback speed is the formant ratio;
        // pitch comes from the grain trigger interval.
        self.playback_speed = self.formant_ratio;

        for generator in 0..2 {
            let slot = self.gen_slot[generator];
            let state = self.gen_state[generator];
            if state == 2 {
                self.voice_buffers[slot][0] = old_sample;
                let detected = self.detected_note;
                if detected > 0.0 {
                    let hz = 440.0_f64 * 2.0_f64.powf((detected as f64 - 69.0) / 12.0);
                    self.vdet[slot] = self.sample_rate / hz as f32;
                } else {
                    self.vdet[slot] = self.sample_rate * 0.002;
                }
                let target = self.target_note;
                if target > 0.0 {
                    let hz = 440.0_f64 * 2.0_f64.powf((target as f64 - 69.0) / 12.0);
                    self.vtarget[slot] = self.sample_rate / hz as f32;
                } else {
                    self.vtarget[slot] = self.sample_rate * 0.002;
                }
                self.vdur[slot] = 1.5 * self.vdet[slot];
                self.gen_state[generator] = 3;
            } else if state == 3 {
                let position = self.gen_pos[generator];
                let position_index = position as i32;
                if position_index >= 0 && (position_index as usize) < GRAIN_MAX {
                    self.voice_buffers[slot][position_index as usize] = old_sample;
                }
                self.gen_pos[generator] += 1.0;
                let position = self.gen_pos[generator];
                if position + 0.5 >= self.vdet[slot] || position >= 2000.0 {
                    let other = generator ^ 1;
                    let other_slot = self.gen_slot[other];
                    let residual = (position + 0.5) - self.vdet[slot];
                    self.vstart[other_slot] = residual;
                    self.gen_pos[other] = residual;
                    self.gen_state[other] = 2;
                    self.gen_state[generator] = 4;
                }
            } else if state == 4 {
                let position = self.gen_pos[generator];
                let position_index = position as i32;
                if position_index >= 0 && (position_index as usize) < GRAIN_MAX {
                    self.voice_buffers[slot][position_index as usize] = old_sample;
                }
                self.gen_pos[generator] += 1.0;
                let position = self.gen_pos[generator];
                if position >= self.vdur[slot] || position >= 2000.0 {
                    let length = position as usize;
                    self.vlen[slot] = length;
                    let fade = (0.5 * position).max(1.0);
                    self.vfade[slot] = fade;
                    self.vfadeoutstart[slot] = position - fade;
                    self.completed_slot = slot;

                    let mut next_slot = None;
                    for candidate in 0..VOICE_COUNT {
                        let in_use = self.playback_map.contains(&(candidate as i32));
                        if in_use || self.gen_slot[0] == candidate || self.gen_slot[1] == candidate
                        {
                            continue;
                        }
                        next_slot = Some(candidate);
                        break;
                    }
                    if let Some(candidate) = next_slot {
                        self.gen_slot[generator] = candidate;
                    }
                    self.gen_pos[generator] = 0.0;
                    self.gen_state[generator] = -1;
                }
            }
        }

        self.pitch_counter += 1.0;
        let mut sum = 0.0f32;
        for voice in 0..VOICE_COUNT {
            if self.playback_phase[voice] < 0.0 {
                continue;
            }
            let new_phase = self.playback_phase[voice] + self.playback_speed;
            self.playback_phase[voice] = new_phase;
            let slot = self.playback_map[voice];
            if slot < 0 || slot as usize >= VOICE_COUNT {
                self.playback_phase[voice] = -1.0;
                self.playback_map[voice] = -1;
                continue;
            }
            let slot = slot as usize;
            let read_position = self.vstart[voice] + new_phase;
            let read_index = read_position as i32;
            let length = self.vlen[slot];
            if read_index < 0 || read_index as usize >= length {
                self.playback_phase[voice] = -1.0;
                self.playback_map[voice] = -1;
                continue;
            }
            let read_index = read_index as usize;
            let fraction = new_phase - (read_position as i32) as f32;
            let first = self.voice_buffers[slot][read_index.min(GRAIN_MAX - 1)];
            let second = if read_index + 1 < length {
                self.voice_buffers[slot][(read_index + 1).min(GRAIN_MAX - 1)]
            } else {
                0.0
            };
            let mut sample = (second - first) * fraction + first;
            let fade = self.vfade[slot];
            if fade > new_phase {
                sample *= new_phase / fade;
            }
            if new_phase > self.vfadeoutstart[slot] {
                sample *= (length as f32 - new_phase) / fade;
            }
            sum += sample;
        }

        if self.pitch_counter >= self.trigger_interval {
            self.pitch_counter -= self.trigger_interval;
            if let Some(voice) = self.playback_phase.iter().position(|&phase| phase < 0.0) {
                self.playback_phase[voice] = 0.0;
                self.playback_map[voice] = self.completed_slot as i32;
                self.trigger_interval = self.vtarget[self.completed_slot];
            }
        }
        sum
    }

    fn process_sample(&mut self, input: f32) -> f32 {
        self.analyze_sample(input);
        self.control_accum += 1.0;
        if self.control_accum >= self.control_interval {
            self.control_accum -= self.control_interval;
            let detected = self.detect_note();
            let target = self.semitones + detected;
            self.detected_note = detected;
            self.target_note = target;
        }

        let wet = self.process_engine_sample(input);
        // Full wet mix, input clamp, Vol=0.5 gain and the reference soft-clip.
        let wet = wet.clamp(-1.0, 1.0);
        let scaled = wet * OUTPUT_GAIN;
        if scaled > 0.9 {
            if scaled <= 1.1 {
                scaled - (scaled - 0.9) * (scaled - 0.9) * 2.5
            } else {
                1.0
            }
        } else if scaled < -0.9 {
            if scaled >= -1.1 {
                (scaled + 0.9) * (scaled + 0.9) * 2.5 + scaled
            } else {
                -1.0
            }
        } else {
            scaled
        }
    }

    fn process_chunk(&mut self, buf: &mut [f32]) {
        for sample in buf.iter_mut() {
            let input = *sample;
            *sample = self.process_sample(input);
        }
    }
}

impl DspStage for GranularPitch {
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

    fn process_blocks(stage: &mut GranularPitch, input: &[f32], block: usize) -> Vec<f32> {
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
        let mut small = GranularPitch::new(sample_rate, 2048);
        let mut large = GranularPitch::new(sample_rate, 2048);
        small.set_params(12.0, 4.32);
        large.set_params(12.0, 4.32);
        let out_small = process_blocks(&mut small, &input, 480);
        let out_large = process_blocks(&mut large, &input, 1024);
        for (index, (a, b)) in out_small.iter().zip(out_large.iter()).enumerate() {
            assert!((a - b).abs() < 1e-6, "index = {index}, a = {a}, b = {b}");
        }
    }

    #[test]
    fn output_is_finite_and_delayed() {
        let sample_rate = 48_000.0;
        let mut stage = GranularPitch::new(sample_rate, 2048);
        stage.set_params(12.0, 4.32);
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

    #[test]
    fn detection_tracks_audio_band_notes() {
        let sample_rate = 48_000.0;
        for f0 in [110.0f32, 220.0, 440.0] {
            let input: Vec<f32> = (0..sample_rate as usize / 2)
                .map(|i| {
                    let t = i as f32 / sample_rate;
                    let mut value = 0.0;
                    let mut harmonic = 1;
                    while f0 * harmonic as f32 <= 2_000.0 {
                        value += (2.0 * PI * f0 * harmonic as f32 * t).sin() / harmonic as f32;
                        harmonic += 1;
                    }
                    0.05 * value
                })
                .collect();
            let mut stage = GranularPitch::new(sample_rate, 2048);
            stage.set_params(0.0, 0.0);
            let output = process_blocks(&mut stage, &input, 480);
            assert!(output.iter().all(|x| x.is_finite()));
            assert!(stage.det_last + 38.0 > 38.0);
        }
    }
}

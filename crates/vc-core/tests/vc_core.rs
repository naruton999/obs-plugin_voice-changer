use std::f32::consts::TAU;

use vc_core::{Params, VoiceChanger};

const SR: f32 = 48_000.0;

fn sine(freq: f32, amp: f32, len: usize, sample_rate: f32) -> Vec<f32> {
    (0..len)
        .map(|i| amp * (TAU * freq * i as f32 / sample_rate).sin())
        .collect()
}

fn rms(buf: &[f32]) -> f32 {
    (buf.iter().map(|s| s * s).sum::<f32>() / buf.len() as f32).sqrt()
}

fn process_blocks(chain: &mut VoiceChanger, input: &[f32], block: usize) -> Vec<f32> {
    let mut out = input.to_vec();
    for chunk in out.chunks_mut(block) {
        chain.process(chunk);
    }
    out
}

#[test]
fn default_chain_preserves_midband_level() {
    let input = sine(1_000.0, 0.25, 48_000, SR);
    let mut chain = VoiceChanger::new(SR, 2048);
    let out = process_blocks(&mut chain, &input, 480);

    let skip = 24_000;
    let ratio = rms(&out[skip..]) / rms(&input[skip..]);
    assert!((ratio - 1.0).abs() < 0.01, "ratio = {ratio}");
    assert!(out.iter().all(|s| s.is_finite()));
}

#[test]
fn bypass_outputs_delayed_input_after_crossfade() {
    let mut chain = VoiceChanger::new(SR, 2048);
    let params = Params {
        bypass: true,
        ..Params::default()
    };
    chain.set_params(params);
    let latency = chain.latency_samples();

    // Let the 10 ms bypass crossfade settle and prime the dry delay line.
    let total = 24_000 + 4_800;
    let input = sine(1_000.0, 0.25, total, SR);
    let mut out = input.clone();
    chain.process(&mut out[..24_000]);
    chain.process(&mut out[24_000..]);

    for i in 24_000..total {
        let expected = input[i - latency];
        assert!(
            (out[i] - expected).abs() < 1e-6,
            "i = {i}, expected = {expected}, actual = {}",
            out[i]
        );
    }
}

#[test]
fn works_at_44k1_and_48k() {
    for sample_rate in [44_100.0_f32, 48_000.0] {
        let len = (sample_rate * 0.5) as usize;
        let input = sine(1_000.0, 0.25, len, sample_rate);
        let mut chain = VoiceChanger::new(sample_rate, 2048);
        let out = process_blocks(&mut chain, &input, 480);

        let ratio = rms(&out[len / 2..]) / rms(&input[len / 2..]);
        assert!(
            (ratio - 1.0).abs() < 0.02,
            "sample_rate = {sample_rate}, ratio = {ratio}"
        );
        assert!(out.iter().all(|s| s.is_finite()));
    }
}

#[test]
fn nan_and_inf_zero_the_block() {
    let mut chain = VoiceChanger::new(SR, 8);
    let mut buf = [
        0.1,
        f32::NAN,
        0.2,
        f32::INFINITY,
        -0.1,
        f32::NEG_INFINITY,
        0.3,
        0.0,
    ];
    chain.process(&mut buf);

    assert!(buf.iter().all(|s| *s == 0.0));
    assert_eq!(chain.error_count(), 1);

    let mut ok = sine(1_000.0, 0.25, 480, SR);
    chain.process(&mut ok);
    assert!(ok.iter().all(|s| s.is_finite()));
    assert_eq!(chain.error_count(), 1);
}

#[test]
fn block_size_does_not_change_output() {
    let input = sine(1_000.0, 0.25, 4_800, SR);
    let mut one_shot = VoiceChanger::new(SR, 2048);
    let mut small_blocks = VoiceChanger::new(SR, 2048);

    let out_one_shot = process_blocks(&mut one_shot, &input, 4_800);
    let out_small_blocks = process_blocks(&mut small_blocks, &input, 48);

    for (a, b) in out_one_shot.iter().zip(out_small_blocks.iter()) {
        assert!((a - b).abs() < 1e-6, "a = {a}, b = {b}");
    }
}

fn goertzel(buf: &[f32], freq: f32, sample_rate: f32) -> f32 {
    let n = buf.len();
    let bin = (freq * n as f32 / sample_rate).round();
    let omega = TAU * bin / n as f32;
    let coeff = 2.0 * omega.cos();
    let (mut s1, mut s2) = (0.0f32, 0.0f32);
    for &value in buf {
        let s0 = value + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - coeff * s1 * s2).sqrt() / n as f32
}

fn vowel(sample_rate: f32, len: usize, f0: f32) -> Vec<f32> {
    let formants = [
        (700.0f32, 130.0f32, 1.0f32),
        (1220.0, 160.0, 0.7),
        (2600.0, 200.0, 0.4),
    ];
    (0..len)
        .map(|i| {
            let t = i as f32 / sample_rate;
            let mut value = 0.0;
            for h in 1..120 {
                let freq = f0 * h as f32;
                if freq > 5000.0 {
                    break;
                }
                let mut amplitude = 0.0;
                for &(formant, bandwidth, gain) in &formants {
                    amplitude += gain * (-((freq - formant) / bandwidth).powi(2)).exp();
                }
                value += amplitude * (TAU * freq * t + (h as f32 * 1.7).sin()).sin();
            }
            value * 0.05
        })
        .collect()
}

#[test]
fn chain_independent_formant_controls_the_envelope() {
    let input = vowel(SR, SR as usize, 120.0);

    let mut independent = VoiceChanger::new(SR, 2048);
    independent.set_params(Params {
        pitch_semitones: 12.0,
        formant_independent: true,
        formant_semitones: 6.0,
        ..Params::default()
    });
    let out_independent = process_blocks(&mut independent, &input, 480);

    let mut following = VoiceChanger::new(SR, 2048);
    following.set_params(Params {
        pitch_semitones: 12.0,
        formant_independent: false,
        ..Params::default()
    });
    let out_following = process_blocks(&mut following, &input, 480);

    let start = (0.40 * SR) as usize;
    let end = (0.90 * SR) as usize;
    let ratio = |out: &[f32]| {
        let segment = &out[start..end];
        // F1 = 700 Hz: +6 semitones puts it near 990 Hz; +12 puts it near 1400 Hz.
        let low = goertzel(segment, 960.0, SR) + goertzel(segment, 1080.0, SR);
        let high = goertzel(segment, 1320.0, SR) + goertzel(segment, 1440.0, SR);
        low / high
    };

    let independent_ratio = ratio(&out_independent);
    let following_ratio = ratio(&out_following);
    assert!(
        independent_ratio > following_ratio * 1.4,
        "independent = {independent_ratio}, following = {following_ratio}"
    );
}

#[test]
fn chain_pitch_shifts_sine_up() {
    let input = sine(440.0, 0.25, 48_000, SR);
    let mut chain = VoiceChanger::new(SR, 2048);
    chain.set_params(Params {
        pitch_semitones: 3.5,
        ..Params::default()
    });

    let out = process_blocks(&mut chain, &input, 480);
    let start = (0.30 * SR) as usize;
    let end = (0.90 * SR) as usize;
    let expected = 440.0 * 2f32.powf(3.5 / 12.0);

    let expected_energy = goertzel(&out[start..end], expected, SR);
    let original_energy = goertzel(&out[start..end], 440.0, SR);
    assert!(
        expected_energy > original_energy * 50.0,
        "expected = {expected_energy}, original = {original_energy}"
    );
}

fn female_psola() -> Params {
    Params {
        pitch_semitones: 11.0,
        psola: true,
        formant_enabled: true,
        formant_independent: true,
        formant_semitones: 5.0,
        hpf_hz: 20.0,
        ..Params::default()
    }
}

#[test]
fn psola_rejects_subharmonic_octave_down() {
    let len = 96_000;
    let input: Vec<f32> = (0..len)
        .map(|i| {
            let t = i as f32 / SR;
            0.1 * ((TAU * 148.0 * t).sin() + 0.1 * (TAU * 74.0 * t + 0.3).sin())
        })
        .collect();
    let mut chain = VoiceChanger::new(SR, 4096);
    chain.set_params(female_psola());
    let out = process_blocks(&mut chain, &input, 480);
    let start = (0.50 * SR) as usize;
    let end = (0.90 * SR) as usize;
    let segment = &out[start..end];
    let expected = 148.0 * 2f32.powf(11.0 / 12.0);
    let expected_energy = goertzel(segment, expected, SR);
    let octave_down_energy = goertzel(segment, expected * 0.5, SR);
    assert!(
        expected_energy > octave_down_energy * 5.0,
        "expected = {expected_energy}, octave down = {octave_down_energy}"
    );
}

#[test]
fn psola_tracks_high_notes() {
    // 600 Hz is above the old 400 Hz tracker limit. It must still be shifted
    // by +11 semitones rather than falling back to the fixed grain spacing.
    let input = sine(600.0, 0.2, 96_000, SR);
    let mut chain = VoiceChanger::new(SR, 4096);
    chain.set_params(female_psola());
    let out = process_blocks(&mut chain, &input, 480);
    let segment = &out[48_000..90_000];
    let expected = 600.0 * 2f32.powf(11.0 / 12.0);
    let shifted = goertzel(segment, expected, SR);
    let original = goertzel(segment, 600.0, SR);
    let fixed_unvoiced = goertzel(segment, 189.0, SR);
    assert!(
        shifted > original * 20.0 && shifted > fixed_unvoiced * 20.0,
        "shifted = {shifted}, original = {original}, fixed = {fixed_unvoiced}"
    );
}

#[test]
fn psola_tracks_low_voice() {
    let input = sine(60.0, 0.2, 96_000, SR);
    let mut chain = VoiceChanger::new(SR, 4096);
    chain.set_params(female_psola());
    let out = process_blocks(&mut chain, &input, 480);
    let segment = &out[48_000..90_000];
    let expected = 60.0 * 2f32.powf(11.0 / 12.0);
    let shifted = goertzel(segment, expected, SR);
    let original = goertzel(segment, 60.0, SR);
    assert!(
        shifted > original * 20.0,
        "shifted = {shifted}, original = {original}"
    );
}

#[test]
fn psola_loud_burst_does_not_insert_silence() {
    let mut input = sine(180.0, 0.2, 48_000, SR);
    for sample in &mut input[12_000..12_100] {
        *sample = 1.2;
    }
    let mut chain = VoiceChanger::new(SR, 2048);
    chain.set_params(female_psola());
    let out = process_blocks(&mut chain, &input, 480);
    let min_rms = out
        .chunks(480)
        .skip(20)
        .take(70)
        .map(rms)
        .fold(f32::INFINITY, f32::min);
    assert!(
        min_rms > 0.03,
        "dropout detected: min window RMS = {min_rms}"
    );
}

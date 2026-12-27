/// Parameters for the whole processing chain.
///
/// Values are clamped to the ranges defined in `docs/DESIGN.md`. Non-finite
/// values are replaced with the defaults by [`Params::sanitized`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub hpf_hz: f32,

    pub pitch_semitones: f32,
    pub phase_vocoder: bool,
    /// Selects the PSOLA pitch engine. Formants are shifted inside the grains.
    pub psola: bool,
    /// Selects the high-fidelity granular PSOLA engine when `psola` is true.
    pub granular: bool,

    pub formant_enabled: bool,
    pub formant_independent: bool,
    pub formant_semitones: f32,

    /// Outputs the dry signal while keeping the processing chain running.
    pub bypass: bool,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            hpf_hz: 80.0,
            pitch_semitones: 0.0,
            phase_vocoder: false,
            psola: false,
            granular: false,
            formant_enabled: true,
            formant_independent: false,
            formant_semitones: 0.0,
            bypass: false,
        }
    }
}

impl Params {
    /// Returns a copy with non-finite values replaced by defaults and all
    /// values clamped to their valid ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let d = Self::default();
        Self {
            hpf_hz: clamp(finite_or(self.hpf_hz, d.hpf_hz), 20.0, 200.0),
            pitch_semitones: clamp(
                finite_or(self.pitch_semitones, d.pitch_semitones),
                -12.0,
                12.0,
            ),
            phase_vocoder: self.phase_vocoder,
            psola: self.psola,
            granular: self.granular,
            formant_enabled: self.formant_enabled,
            formant_independent: self.formant_independent,
            formant_semitones: clamp(
                finite_or(self.formant_semitones, d.formant_semitones),
                -12.0,
                12.0,
            ),
            bypass: self.bypass,
        }
    }
}

fn finite_or(value: f32, default: f32) -> f32 {
    if value.is_finite() { value } else { default }
}

fn clamp(value: f32, min: f32, max: f32) -> f32 {
    value.max(min).min(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_spec() {
        let p = Params::default();
        assert_eq!(p.hpf_hz, 80.0);
        assert_eq!(p.pitch_semitones, 0.0);
        assert!(!p.phase_vocoder);
        assert!(!p.psola);
        assert!(!p.granular);
        assert!(p.formant_enabled);
        assert!(!p.formant_independent);
        assert_eq!(p.formant_semitones, 0.0);
        assert!(!p.bypass);
    }

    #[test]
    fn clamps_out_of_range_values() {
        let p = Params {
            hpf_hz: 1_000.0,
            pitch_semitones: -50.0,
            formant_semitones: 50.0,
            ..Params::default()
        }
        .sanitized();

        assert_eq!(p.hpf_hz, 200.0);
        assert_eq!(p.pitch_semitones, -12.0);
        assert_eq!(p.formant_semitones, 12.0);
    }

    #[test]
    fn replaces_non_finite_values_with_defaults() {
        let p = Params {
            hpf_hz: f32::NAN,
            pitch_semitones: f32::INFINITY,
            formant_semitones: f32::NEG_INFINITY,
            ..Params::default()
        }
        .sanitized();

        assert_eq!(p.hpf_hz, 80.0);
        assert_eq!(p.pitch_semitones, 0.0);
        assert_eq!(p.formant_semitones, 0.0);
    }
}

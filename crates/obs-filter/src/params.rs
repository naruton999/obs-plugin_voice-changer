use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use vc_core::Params;

/// Lock-free parameter store shared between the OBS main thread and the audio
/// thread.
///
/// `update` writes and `filter_audio` reads once per block. Each field is
/// independent, so a block can observe a mix of old and new values. This is
/// acceptable because `vc-core` smooths parameter changes over 10–20 ms.
pub(crate) struct AtomicParams {
    hpf_hz: AtomicU32,

    pitch_semitones: AtomicU32,
    phase_vocoder: AtomicBool,
    psola: AtomicBool,
    granular: AtomicBool,

    formant_enabled: AtomicBool,
    formant_independent: AtomicBool,
    formant_semitones: AtomicU32,

    bypass: AtomicBool,
}

impl AtomicParams {
    pub(crate) fn new(params: Params) -> Self {
        let store = Self {
            hpf_hz: AtomicU32::new(0),
            pitch_semitones: AtomicU32::new(0),
            phase_vocoder: AtomicBool::new(false),
            psola: AtomicBool::new(false),
            granular: AtomicBool::new(false),
            formant_enabled: AtomicBool::new(false),
            formant_independent: AtomicBool::new(false),
            formant_semitones: AtomicU32::new(0),
            bypass: AtomicBool::new(false),
        };
        store.store(params);
        store
    }

    pub(crate) fn store(&self, params: Params) {
        self.hpf_hz
            .store(params.hpf_hz.to_bits(), Ordering::Relaxed);

        self.pitch_semitones
            .store(params.pitch_semitones.to_bits(), Ordering::Relaxed);
        self.phase_vocoder
            .store(params.phase_vocoder, Ordering::Relaxed);
        self.psola.store(params.psola, Ordering::Relaxed);
        self.granular.store(params.granular, Ordering::Relaxed);

        self.formant_enabled
            .store(params.formant_enabled, Ordering::Relaxed);
        self.formant_independent
            .store(params.formant_independent, Ordering::Relaxed);
        self.formant_semitones
            .store(params.formant_semitones.to_bits(), Ordering::Relaxed);

        self.bypass.store(params.bypass, Ordering::Relaxed);
    }

    pub(crate) fn load(&self) -> Params {
        Params {
            hpf_hz: f32::from_bits(self.hpf_hz.load(Ordering::Relaxed)),
            pitch_semitones: f32::from_bits(self.pitch_semitones.load(Ordering::Relaxed)),
            phase_vocoder: self.phase_vocoder.load(Ordering::Relaxed),
            psola: self.psola.load(Ordering::Relaxed),
            granular: self.granular.load(Ordering::Relaxed),
            formant_enabled: self.formant_enabled.load(Ordering::Relaxed),
            formant_independent: self.formant_independent.load(Ordering::Relaxed),
            formant_semitones: f32::from_bits(self.formant_semitones.load(Ordering::Relaxed)),
            bypass: self.bypass.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn non_default_params() -> Params {
        Params {
            hpf_hz: 120.0,
            pitch_semitones: 3.5,
            phase_vocoder: true,
            psola: true,
            granular: true,
            formant_enabled: false,
            formant_independent: true,
            formant_semitones: 2.5,
            bypass: true,
        }
    }

    #[test]
    fn round_trips_parameters() {
        let params = non_default_params();
        let store = AtomicParams::new(params);
        assert_eq!(store.load(), params);
    }

    #[test]
    fn store_replaces_all_fields() {
        let store = AtomicParams::new(Params::default());
        store.store(non_default_params());
        assert_eq!(store.load(), non_default_params());
    }
}

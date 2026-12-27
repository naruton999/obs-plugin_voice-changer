/// Preset values loaded from `presets/*.toml`.
///
/// Only the fields used by this plugin are stored. Unknown fields and sections
/// are ignored so that presets remain forward compatible.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Preset {
    pub hpf_hz: f32,

    pub pitch_semitones: f32,
    pub phase_vocoder: bool,
    pub psola: bool,
    pub granular: bool,

    pub formant_enabled: bool,
    /// When false, formants follow the pitch shift instead of using
    /// `formant_semitones`.
    pub formant_independent: bool,
    pub formant_semitones: f32,
}

impl Default for Preset {
    fn default() -> Self {
        Self {
            hpf_hz: 80.0,
            pitch_semitones: 0.0,
            phase_vocoder: false,
            psola: false,
            granular: false,
            formant_enabled: true,
            formant_independent: true,
            formant_semitones: 0.0,
        }
    }
}

#[cfg(not(test))]
pub(crate) struct PresetEntry {
    pub file: String,
    pub display: String,
    pub preset: Preset,
}

/// Reads the top-level `name` field used as the UI label.
pub(crate) fn parse_name(text: &str) -> Option<String> {
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            break;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() == "name" {
            let value = value.trim().trim_matches('"');
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

pub(crate) fn parse(text: &str) -> Result<Preset, String> {
    let mut preset = Preset::default();
    let mut version = None;
    let mut section = "";

    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            section = &line[1..line.len() - 1];
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();

        if section.is_empty() {
            if key == "schema_version" {
                version = value.parse::<i32>().ok();
            }
            continue;
        }

        match section {
            "input" if key == "hpf_hz" => {
                preset.hpf_hz = parse_f32(value)?;
            }
            "pitch" if key == "semitones" => {
                preset.pitch_semitones = parse_f32(value)?;
            }
            "pitch" if key == "phase_vocoder" => {
                preset.phase_vocoder = value == "true";
            }
            "pitch" if key == "psola" => {
                preset.psola = value == "true";
            }
            "pitch" if key == "granular" => {
                preset.granular = value == "true";
            }
            "formant" => match key {
                "enabled" => preset.formant_enabled = value == "true",
                "independent" => preset.formant_independent = value == "true",
                "semitones" => preset.formant_semitones = parse_f32(value)?,
                _ => {}
            },
            _ => {}
        }
    }

    match version {
        Some(1) => Ok(preset),
        Some(other) => Err(format!("unsupported schema_version: {other}")),
        None => Err("missing schema_version".to_string()),
    }
}

fn parse_f32(value: &str) -> Result<f32, String> {
    value
        .parse::<f32>()
        .map_err(|_| format!("invalid number: {value}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_general_female() {
        let text = include_str!("../../../presets/general-female.toml");
        let preset = parse(text).unwrap();
        assert_eq!(parse_name(text).as_deref(), Some("一般女性"));
        assert_eq!(preset.hpf_hz, 20.0);
        assert_eq!(preset.pitch_semitones, 11.0);
        assert!(!preset.phase_vocoder);
        assert!(preset.psola);
        assert!(!preset.granular);
        assert!(preset.formant_enabled);
        assert!(preset.formant_independent);
        assert_eq!(preset.formant_semitones, 5.0);
    }

    #[test]
    fn parses_calm_male() {
        let text = include_str!("../../../presets/calm-male.toml");
        let preset = parse(text).unwrap();
        assert_eq!(parse_name(text).as_deref(), Some("落ち着いた男性"));
        assert_eq!(preset.hpf_hz, 80.0);
        assert_eq!(preset.pitch_semitones, -3.0);
        assert!(!preset.phase_vocoder);
        assert!(preset.psola);
        assert!(preset.granular);
        assert!(preset.formant_enabled);
        assert!(preset.formant_independent);
        assert_eq!(preset.formant_semitones, -2.0);
    }

    #[test]
    fn parses_general_male() {
        let text = include_str!("../../../presets/general-male.toml");
        let preset = parse(text).unwrap();
        assert_eq!(parse_name(text).as_deref(), Some("一般男性"));
        assert_eq!(preset.hpf_hz, 80.0);
        assert_eq!(preset.pitch_semitones, 0.0);
        assert!(!preset.phase_vocoder);
        assert!(!preset.psola);
        assert!(!preset.formant_enabled);
        assert!(preset.formant_independent);
        assert_eq!(preset.formant_semitones, 0.0);
    }

    #[test]
    fn parses_all_bundled_presets() {
        for text in [
            include_str!("../../../presets/general-female.toml"),
            include_str!("../../../presets/general-male.toml"),
            include_str!("../../../presets/calm-male.toml"),
        ] {
            parse(text).unwrap();
        }
    }

    #[test]
    fn parses_formant_independent_false() {
        let text = r#"
schema_version = 1
[pitch]
semitones = 12.0
[formant]
independent = false
semitones = 4.4
"#;
        let preset = parse(text).unwrap();
        assert!(!preset.formant_independent);
        assert_eq!(preset.formant_semitones, 4.4);
    }

    #[test]
    fn ignores_legacy_and_unknown_fields() {
        let text = r#"
schema_version = 1
name = "test"
unknown = 1

[input]
hpf_hz = 55.0
gain_db = -3.0
future_field = true

[gate]
enabled = true

[tone]
low_db = 3.0

[compressor]
enabled = true

[output]
gain_db = 2.0

[reference]
low_shelf = { freq = 180.0, gain_db = -1.0 }
"#;
        let preset = parse(text).unwrap();
        assert_eq!(preset.hpf_hz, 55.0);
        assert_eq!(preset.pitch_semitones, 0.0);
    }

    #[test]
    fn rejects_unsupported_schema() {
        let text = "schema_version = 2\n[pitch]\nsemitones = 3.0\n";
        assert!(parse(text).is_err());
    }

    #[test]
    fn rejects_missing_schema() {
        assert!(parse("[pitch]\nsemitones = 3.0\n").is_err());
    }
}

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Musical scales supported by Soralus's AI-assisted pitch snapping tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MusicalScale {
    #[default]
    Chromatic,
    Major,
    NaturalMinor,
    HarmonicMinor,
    PentatonicMajor,
    PentatonicMinor,
    Dorian,
    Mixolydian,
}

impl MusicalScale {
    /// Semitone intervals above the root belonging to this scale.
    #[must_use]
    pub const fn intervals(self) -> &'static [i32] {
        match self {
            Self::Chromatic => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            Self::Major => &[0, 2, 4, 5, 7, 9, 11],
            Self::NaturalMinor => &[0, 2, 3, 5, 7, 8, 10],
            Self::HarmonicMinor => &[0, 2, 3, 5, 7, 8, 11],
            Self::PentatonicMajor => &[0, 2, 4, 7, 9],
            Self::PentatonicMinor => &[0, 3, 5, 7, 10],
            Self::Dorian => &[0, 2, 3, 5, 7, 9, 10],
            Self::Mixolydian => &[0, 2, 4, 5, 7, 9, 10],
        }
    }
}

/// Parse a musical root name (`"C"`, `"C#"`, `"Db"`, ..., `"B"`) into pitch class `0..=11`.
#[must_use]
pub fn parse_root_pitch_class(root: &str) -> Option<i32> {
    match root.trim().to_ascii_uppercase().as_str() {
        "C" => Some(0),
        "C#" | "DB" => Some(1),
        "D" => Some(2),
        "D#" | "EB" => Some(3),
        "E" => Some(4),
        "F" => Some(5),
        "F#" | "GB" => Some(6),
        "G" => Some(7),
        "G#" | "AB" => Some(8),
        "A" => Some(9),
        "A#" | "BB" => Some(10),
        "B" => Some(11),
        _ => None,
    }
}

/// Snap a fractional MIDI pitch toward the nearest note in `(root_pc, scale)`
/// blended by `strength` (`0.0..=1.0`).
#[must_use]
pub fn snap_midi_to_scale(midi: f32, root_pc: i32, scale: MusicalScale, strength: f32) -> f32 {
    let clamped_strength = strength.clamp(0.0, 1.0);
    if clamped_strength <= 0.0 {
        return midi;
    }

    let root = root_pc.rem_euclid(12);
    let base_octave = (midi.floor() as i32).div_euclid(12);
    let mut best_target = midi.round();
    let mut best_dist = f32::INFINITY;

    for octave in (base_octave - 1)..=(base_octave + 1) {
        for &interval in scale.intervals() {
            let candidate = (octave * 12 + root + interval) as f32;
            let dist = (candidate - midi).abs();
            if dist < best_dist {
                best_dist = dist;
                best_target = candidate;
            }
        }
    }

    midi + (best_target - midi) * clamped_strength
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_c_sharp_into_c_major() {
        assert_eq!(parse_root_pitch_class("C"), Some(0));
        assert_eq!(parse_root_pitch_class("Bb"), Some(10));
        // C#4 (61.2) snaps cleanly to D4 (62.0) in C major.
        let snapped = snap_midi_to_scale(61.2, 0, MusicalScale::Major, 1.0);
        assert!((snapped - 62.0).abs() < 1e-5);
        // Half-strength pulls halfway toward D4.
        let half = snap_midi_to_scale(61.2, 0, MusicalScale::Major, 0.5);
        assert!((half - 61.6).abs() < 1e-5);
    }

    #[test]
    fn parses_enharmonic_roots_and_snaps_across_scales() {
        assert_eq!(parse_root_pitch_class("f#"), Some(6));
        assert_eq!(parse_root_pitch_class("Gb"), Some(6));
        assert_eq!(parse_root_pitch_class("invalid"), None);

        // Zero strength leaves pitch untouched.
        assert!((snap_midi_to_scale(63.4, 0, MusicalScale::Major, 0.0) - 63.4).abs() < 1e-6);
        // A natural minor contains C (60), D (62), E (64), F (65), G (67), A (69), B (71).
        let minor = snap_midi_to_scale(61.1, 9, MusicalScale::NaturalMinor, 1.0);
        assert!((minor - 62.0).abs() < 1e-5);
        // Chromatic snaps any pitch to its nearest integer semitone.
        let chrom = snap_midi_to_scale(66.3, 0, MusicalScale::Chromatic, 1.0);
        assert!((chrom - 66.0).abs() < 1e-5);
    }
}

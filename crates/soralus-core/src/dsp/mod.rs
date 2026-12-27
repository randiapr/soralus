//! Pure-Rust, `#![forbid(unsafe_code)]`, zero-dependency spectral DSP primitives
//! powering Soralus's Melodic, Percussive, and Polyphonic DNA engines.

pub mod dna;
pub mod fft;
pub mod percussive;
pub mod pitch;
pub mod spectral;

/// Maximum number of harmonic partials modeled per note frame.
pub const MAX_HARMONICS: usize = 32;

/// Number of log-spaced spectral/formant envelope bins (`ENV_MIN_HZ..=ENV_MAX_HZ`).
pub const ENVELOPE_BINS: usize = 32;

/// Maximum simultaneous polyphonic voices extracted per frame in DNA mode.
pub const MAX_POLYPHONY: usize = 6;

/// Lowest frequency represented in the vocal spectral formant envelope (Hz).
pub const ENV_MIN_HZ: f32 = 75.0;

/// Highest frequency represented in the vocal spectral formant envelope (Hz).
pub const ENV_MAX_HZ: f32 = 12_000.0;

/// Convert frequency in Hz to fractional MIDI note number (`A4 = 440 Hz = 69.0`).
#[must_use]
#[inline]
pub fn hz_to_midi(hz: f32) -> f32 {
    if hz <= 0.0 {
        return 0.0;
    }
    69.0 + 12.0 * (hz / 440.0).log2()
}

/// Convert fractional MIDI note number to frequency in Hz (`69.0 -> 440.0 Hz`).
#[must_use]
#[inline]
pub fn midi_to_hz(midi: f32) -> f32 {
    440.0 * 2.0_f32.powf((midi - 69.0) / 12.0)
}

/// Center frequency (Hz) of log-spaced spectral envelope bin `bin` in `0..ENVELOPE_BINS`.
#[must_use]
#[inline]
pub fn envelope_bin_hz(bin: usize) -> f32 {
    let frac = bin.min(ENVELOPE_BINS - 1) as f32 / (ENVELOPE_BINS - 1) as f32;
    ENV_MIN_HZ * (ENV_MAX_HZ / ENV_MIN_HZ).powf(frac)
}

/// Evaluate a smooth log-frequency spectral envelope at `hz` using log-amplitude interpolation.
#[must_use]
#[inline]
pub fn eval_envelope(env: &[f32; ENVELOPE_BINS], hz: f32) -> f32 {
    let clamped = hz.clamp(ENV_MIN_HZ, ENV_MAX_HZ);
    let log_span = (ENV_MAX_HZ / ENV_MIN_HZ).ln();
    let pos = ((clamped / ENV_MIN_HZ).ln() / log_span) * (ENVELOPE_BINS - 1) as f32;
    let i0 = (pos.floor() as usize).min(ENVELOPE_BINS - 1);
    let i1 = (i0 + 1).min(ENVELOPE_BINS - 1);
    let frac = (pos - i0 as f32).clamp(0.0, 1.0);
    let v0 = env[i0].max(1e-7).ln();
    let v1 = env[i1].max(1e-7).ln();
    (v0 + (v1 - v0) * frac).exp()
}

/// Compute root-mean-square amplitude of a slice.
#[must_use]
#[inline]
pub fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&x| x * x).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

/// Mix planar channels down to mono.
#[must_use]
pub fn mix_to_mono(channels: &[Vec<f32>]) -> Vec<f32> {
    let len = channels.first().map_or(0, Vec::len);
    if len == 0 || channels.is_empty() {
        return Vec::new();
    }
    let inv = 1.0 / channels.len() as f32;
    let mut mono = vec![0.0_f32; len];
    for ch in channels {
        for (dst, &s) in mono.iter_mut().zip(ch.iter()) {
            *dst += s * inv;
        }
    }
    mono
}

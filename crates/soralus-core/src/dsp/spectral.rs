//! Spectral analysis, sibilance/unpitched separation, harmonic partial & formant
//! envelope extraction, and phase-coherent harmonic-minus-residual decomposition.

use crate::dsp::fft::{Complex32, Radix2Fft, hann_window, parabolic_peak_log};
use crate::dsp::{ENVELOPE_BINS, MAX_HARMONICS, compute_rms, envelope_bin_hz};
use crate::model::{HarmonicFrame, SibilanceSpan};
use std::f32::consts::TAU;

/// Zero-phase STFT frame spectrum (`0..=fft_size/2`) normalized so pure sinusoids
/// read directly in peak linear amplitude.
#[derive(Clone, Debug)]
pub struct SpectralFrame {
    pub bins: Vec<Complex32>,
    pub mags: Vec<f32>,
}

/// Voicing and sibilance classification for one analysis frame.
#[derive(Clone, Copy, Debug)]
pub struct FrameVoicing {
    /// Voiced harmonicity confidence in `0.0..=1.0`.
    pub harmonicity: f32,
    /// Unpitched / sibilance score in `0.0..=1.0`.
    pub sibilance_score: f32,
    /// True when the frame is dominated by consonant sibilance ("S", "T", "K") or breath noise.
    pub is_sibilant: bool,
    /// Frame RMS energy.
    pub rms: f32,
    /// Spectral centroid in Hz.
    pub centroid_hz: f32,
}

/// Compute a zero-phase STFT frame (`fftshift`ed by `size / 2`) so phase at the
/// center of the analysis window is directly `arg(X[k])`.
#[must_use]
pub fn analyze_zero_phase_frame(
    samples: &[f32],
    window: &[f32],
    win_sum: f32,
    fft: &Radix2Fft,
    scratch: &mut [Complex32],
) -> SpectralFrame {
    let size = fft.size();
    let half = size / 2;
    for i in 0..size {
        let s = samples.get(i).copied().unwrap_or(0.0) * window[i];
        scratch[(i + half) % size] = Complex32::new(s, 0.0);
    }
    fft.fft(scratch);

    let scale = 2.0 / win_sum.max(1e-6);
    let num_bins = half + 1;
    let mut bins = Vec::with_capacity(num_bins);
    let mut mags = Vec::with_capacity(num_bins);
    for (k, &c) in scratch.iter().take(num_bins).enumerate() {
        let s = if k == 0 || k == half {
            scale * 0.5
        } else {
            scale
        };
        let scaled = Complex32::new(c.re * s, c.im * s);
        bins.push(scaled);
        mags.push(scaled.norm());
    }
    SpectralFrame { bins, mags }
}

/// Classify a frame into voiced/harmonic vs. unpitched/sibilant noise.
#[must_use]
pub fn classify_frame_voicing(
    window_samples: &[f32],
    mags: &[f32],
    sample_rate: f32,
    fft_size: usize,
    sibilance_threshold: f32,
) -> FrameVoicing {
    let rms = compute_rms(window_samples);
    if rms < 1e-6 || mags.len() < 4 {
        return FrameVoicing {
            harmonicity: 0.0,
            sibilance_score: 0.0,
            is_sibilant: false,
            rms,
            centroid_hz: 0.0,
        };
    }

    let bin_hz = sample_rate / fft_size as f32;
    let low_start = ((80.0 / bin_hz).floor() as usize).max(1);
    let low_end = ((3200.0 / bin_hz).ceil() as usize).min(mags.len() - 1);
    let high_start = ((3500.0 / bin_hz).floor() as usize).min(mags.len() - 1);
    let high_end = ((12_000.0 / bin_hz).ceil() as usize).min(mags.len() - 1);

    let mut low_energy = 0.0_f32;
    let mut high_energy = 0.0_f32;
    let mut log_sum = 0.0_f32;
    let mut lin_sum = 0.0_f32;
    let mut flat_count = 0usize;
    let mut weighted_hz = 0.0_f32;
    let mut mag_sum = 0.0_f32;

    for (k, &m) in mags.iter().enumerate().skip(1) {
        let e = m * m;
        let hz = k as f32 * bin_hz;
        if k >= low_start && k <= low_end {
            low_energy += e;
        }
        if k >= high_start && k <= high_end {
            high_energy += e;
        }
        if k >= low_start && k <= high_end {
            log_sum += (m.max(1e-7)).ln();
            lin_sum += m.max(1e-7);
            flat_count += 1;
        }
        weighted_hz += hz * m;
        mag_sum += m;
    }

    let hf_ratio = high_energy / (low_energy + high_energy + 1e-12);
    let flatness = if flat_count > 0 && lin_sum > 1e-9 {
        let geo = (log_sum / flat_count as f32).exp();
        let arith = lin_sum / flat_count as f32;
        (geo / arith).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // Zero-crossing rate on the time-domain frame.
    let mut zc = 0usize;
    for pair in window_samples.windows(2) {
        if (pair[0] >= 0.0) != (pair[1] >= 0.0) {
            zc += 1;
        }
    }
    let zcr = zc as f32 / window_samples.len().max(1) as f32;
    let centroid_hz = if mag_sum > 1e-9 {
        weighted_hz / mag_sum
    } else {
        0.0
    };

    // Combine HF energy dominance, broadband flatness, and zero-crossing rate.
    let zcr_score = ((zcr - 0.08) / 0.18).clamp(0.0, 1.0);
    let flat_score = ((flatness - 0.12) / 0.45).clamp(0.0, 1.0);
    let sibilance_score = (0.55 * hf_ratio + 0.25 * flat_score + 0.20 * zcr_score).clamp(0.0, 1.0);

    let is_sibilant =
        hf_ratio > 0.48 || sibilance_score >= sibilance_threshold || (zcr > 0.18 && flatness > 0.3);
    let harmonicity = if is_sibilant {
        (1.0 - sibilance_score).clamp(0.0, 0.25)
    } else {
        (1.0 - 0.65 * flatness - 0.45 * hf_ratio).clamp(0.0, 1.0)
    };

    FrameVoicing {
        harmonicity,
        sibilance_score,
        is_sibilant,
        rms,
        centroid_hz,
    }
}

/// Group contiguous sibilant frames into [`SibilanceSpan`]s for UI visualization & diagnostics.
#[must_use]
pub fn collect_sibilance_spans(
    voicings: &[FrameVoicing],
    hop_size: usize,
    silence_rms: f32,
) -> Vec<SibilanceSpan> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    let mut peak_intensity = 0.0_f32;
    let mut count = 0usize;

    let flush =
        |spans: &mut Vec<SibilanceSpan>, start_idx: usize, frames: usize, intensity: f32| {
            if frames >= 2 {
                spans.push(SibilanceSpan {
                    start_sample: start_idx * hop_size,
                    duration_samples: frames * hop_size,
                    intensity: intensity.clamp(0.1, 1.0),
                });
            }
        };

    for (idx, v) in voicings.iter().enumerate() {
        let active = v.is_sibilant && v.rms >= silence_rms * 0.6;
        if active {
            if start.is_none() {
                start = Some(idx);
                peak_intensity = v.sibilance_score;
                count = 1;
            } else {
                peak_intensity = peak_intensity.max(v.sibilance_score);
                count += 1;
            }
        } else if let Some(s) = start.take() {
            flush(&mut spans, s, count, peak_intensity);
            peak_intensity = 0.0;
            count = 0;
        }
    }
    if let Some(s) = start {
        flush(&mut spans, s, count, peak_intensity);
    }
    spans
}

/// Extract harmonic amplitudes, zero-phase center phases, and formant envelope for a single F0.
#[must_use]
pub fn extract_harmonic_frame(
    mono_spec: &SpectralFrame,
    channel_specs: &[&SpectralFrame],
    f0_hz: f32,
    voiced_weight: f32,
    sample_rate: f32,
    fft_size: usize,
) -> (HarmonicFrame, Vec<[Complex32; MAX_HARMONICS]>) {
    let bin_hz = sample_rate / fft_size as f32;
    let nyquist_limit = sample_rate * 0.45;
    let max_bin = mono_spec.mags.len().saturating_sub(1);

    let mut amplitudes = [0.0_f32; MAX_HARMONICS];
    let mut phases = [0.0_f32; MAX_HARMONICS];
    let mut per_ch_complex: Vec<[Complex32; MAX_HARMONICS]> =
        vec![[Complex32::ZERO; MAX_HARMONICS]; channel_specs.len().max(1)];

    let mut left_energy = 0.0_f32;
    let mut right_energy = 0.0_f32;
    let mut knots: Vec<(f32, f32)> = Vec::with_capacity(MAX_HARMONICS);

    for h in 0..MAX_HARMONICS {
        let target_hz = f0_hz * (h + 1) as f32;
        if target_hz >= nyquist_limit || target_hz <= 20.0 {
            break;
        }
        let nominal_bin = target_hz / bin_hz;
        let search_radius = ((target_hz * 0.025) / bin_hz).clamp(1.0, 4.0).ceil() as usize;
        let center_idx = (nominal_bin.round() as usize).clamp(1, max_bin);
        let lo = center_idx.saturating_sub(search_radius).max(1);
        let hi = (center_idx + search_radius).min(max_bin);

        let mut best_bin = center_idx;
        let mut best_mag = mono_spec.mags[center_idx];
        for (b, &m) in mono_spec.mags.iter().enumerate().take(hi + 1).skip(lo) {
            if m > best_mag {
                best_mag = m;
                best_bin = b;
            }
        }

        let (_refined_bin, refined_amp) = parabolic_peak_log(&mono_spec.mags, best_bin);
        let amp = (refined_amp * voiced_weight).max(0.0);
        let phase = mono_spec.bins[best_bin].arg();
        amplitudes[h] = amp;
        phases[h] = phase;

        if amp > 1e-6 {
            knots.push((target_hz, amp));
        }

        for (ch_idx, ch_spec) in channel_specs.iter().enumerate() {
            let (_cb, ch_amp) = parabolic_peak_log(&ch_spec.mags, best_bin);
            let ch_phase = ch_spec.bins[best_bin].arg();
            per_ch_complex[ch_idx][h] = Complex32::from_polar(ch_amp * voiced_weight, ch_phase);
            if ch_idx == 0 {
                left_energy += ch_amp * ch_amp;
            } else if ch_idx == 1 {
                right_energy += ch_amp * ch_amp;
            }
        }
    }

    let pan = if channel_specs.len() >= 2 && (left_energy + right_energy) > 1e-12 {
        let l = left_energy.sqrt();
        let r = right_energy.sqrt();
        ((r - l) / (r + l)).clamp(-1.0, 1.0)
    } else {
        0.0
    };

    let envelope = build_spectral_envelope(&knots);
    (
        HarmonicFrame {
            f0_hz,
            voiced_weight,
            pan,
            amplitudes,
            phases,
            envelope,
        },
        per_ch_complex,
    )
}

/// Build a smooth 32-bin log-frequency formant envelope from `(freq_hz, amplitude)` knots.
#[must_use]
pub fn build_spectral_envelope(knots: &[(f32, f32)]) -> [f32; ENVELOPE_BINS] {
    if knots.is_empty() {
        return [1e-6; ENVELOPE_BINS];
    }

    let mut sorted: Vec<(f32, f32)> = knots
        .iter()
        .copied()
        .filter(|&(f, a)| f.is_finite() && f > 10.0 && a.is_finite() && a > 0.0)
        .collect();
    if sorted.is_empty() {
        return [1e-6; ENVELOPE_BINS];
    }
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut log_env = [0.0_f32; ENVELOPE_BINS];
    for (bin, slot) in log_env.iter_mut().enumerate() {
        let hz = envelope_bin_hz(bin);
        let log_hz = hz.ln();
        let val = if hz <= sorted[0].0 {
            let octaves_below = (sorted[0].0 / hz).log2();
            sorted[0].1.max(1e-6).ln() - 0.5 * octaves_below
        } else if hz >= sorted[sorted.len() - 1].0 {
            let octaves_above = (hz / sorted[sorted.len() - 1].0).log2();
            sorted[sorted.len() - 1].1.max(1e-6).ln() - 1.2 * octaves_above
        } else {
            let pos = sorted.partition_point(|&(f, _)| f < hz);
            let (f0, a0) = sorted[pos - 1];
            let (f1, a1) = sorted[pos];
            let t = ((log_hz - f0.ln()) / (f1.ln() - f0.ln()).max(1e-6)).clamp(0.0, 1.0);
            let l0 = a0.max(1e-6).ln();
            let l1 = a1.max(1e-6).ln();
            l0 + (l1 - l0) * t
        };
        *slot = val;
    }

    // Light 3-tap smoothing in log-amplitude domain so formants stay continuous.
    let mut smoothed = [0.0_f32; ENVELOPE_BINS];
    for i in 0..ENVELOPE_BINS {
        let prev = log_env[i.saturating_sub(1)];
        let cur = log_env[i];
        let next = log_env[(i + 1).min(ENVELOPE_BINS - 1)];
        smoothed[i] = (0.2 * prev + 0.6 * cur + 0.2 * next).exp().max(1e-6);
    }
    smoothed
}

/// Reconstruct a single note blob's exact unedited per-channel harmonic waveform via
/// zero-phase COLA overlap-add sinusoidal synthesis.
///
/// Each frame in `per_ch_frames[frame_idx][ch][h]` stores the complex harmonic partial
/// at the frame center (`start_sample + frame_idx * hop_size + window_size / 2`).
#[must_use]
pub fn synthesize_exact_harmonic_blob(
    f0_per_frame: &[f32],
    per_ch_frames: &[Vec<[Complex32; MAX_HARMONICS]>],
    num_channels: usize,
    duration_samples: usize,
    window_size: usize,
    hop_size: usize,
    sample_rate: f32,
) -> Vec<Vec<f32>> {
    let ch_count = num_channels.max(1);
    let mut out = vec![vec![0.0_f32; duration_samples]; ch_count];
    if duration_samples == 0 || f0_per_frame.is_empty() || per_ch_frames.is_empty() {
        return out;
    }

    let synth_win = hann_window(window_size);
    let half = window_size / 2;
    let nyquist_limit = sample_rate * 0.45;
    // Constant interior COLA gain for Hann windows overlapping by `hop_size`:
    // dividing by this constant instead of per-sample `norm[i]` ensures each blob
    // tapers C^1-smoothly from 0 -> 1 at onset and 1 -> 0 at offset (zero 1-sample
    // cliffs in the residual) AND ensures adjacent overlapping blobs partition unity
    // identically (sum == 1.0, zero double-subtraction in the residual).
    let cola_gain = (window_size as f32) / (2.0 * hop_size.max(1) as f32);
    let inv_cola = 1.0 / cola_gain.max(1e-4);

    for (frame_idx, (&f0, ch_partials)) in f0_per_frame.iter().zip(per_ch_frames.iter()).enumerate()
    {
        if f0 <= 20.0 {
            continue;
        }
        let frame_origin = frame_idx * hop_size;
        let center_offset = half as isize;

        for ch in 0..ch_count {
            let partials = &ch_partials[ch.min(ch_partials.len() - 1)];
            let dst_ch = &mut out[ch];
            for (h, c) in partials.iter().enumerate() {
                let amp = c.norm();
                if amp < 1e-6 {
                    continue;
                }
                let freq = f0 * (h + 1) as f32;
                if freq >= nyquist_limit {
                    break;
                }
                let phase0 = c.arg();
                let omega = TAU * freq / sample_rate;
                for (w_i, &w) in synth_win.iter().enumerate() {
                    let dst = frame_origin + w_i;
                    if dst >= duration_samples {
                        break;
                    }
                    let dt = (w_i as isize - center_offset) as f32;
                    dst_ch[dst] += w * amp * (omega * dt + phase0).cos();
                }
            }
        }
    }

    for ch in &mut out {
        for s in ch {
            *s *= inv_cola;
        }
    }
    out
}

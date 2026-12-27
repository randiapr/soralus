//! Refined YIN pitch estimation and perceptually weighted Musical Pitch Center calculation.

use crate::dsp::hz_to_midi;

/// Frame-level pitch observation used to compute a note blob's perceived musical pitch center.
#[derive(Clone, Copy, Debug)]
pub struct PitchFrameSample {
    /// Fractional MIDI pitch detected on this frame.
    pub midi: f32,
    /// Frame RMS amplitude.
    pub rms: f32,
    /// Frame voiced harmonicity (`0.0..=1.0`).
    pub harmonicity: f32,
}

/// YIN cumulative mean normalized difference fundamental-frequency estimator.
#[must_use]
pub fn yin_pitch_hz(
    window: &[f32],
    sample_rate: f32,
    min_tau: usize,
    max_tau: usize,
    threshold: f32,
    diff: &mut [f32],
    cmnd: &mut [f32],
) -> Option<f32> {
    let half = window.len() / 2;
    let limit = max_tau.min(half);
    if min_tau >= limit {
        return None;
    }
    diff[0] = 0.0;
    cmnd[0] = 1.0;

    let mut running_sum = 0.0_f32;
    for tau in 1..=limit {
        let mut sum = 0.0_f32;
        for i in 0..half {
            let d = window[i] - window[i + tau];
            sum += d * d;
        }
        diff[tau] = sum;
        running_sum += sum;
        cmnd[tau] = if running_sum > 1e-12 {
            sum * tau as f32 / running_sum
        } else {
            1.0
        };
    }

    let mut tau = min_tau;
    while tau < limit {
        if cmnd[tau] < threshold {
            while tau + 1 < limit && cmnd[tau + 1] < cmnd[tau] {
                tau += 1;
            }
            let refined_tau = parabolic_interpolate(cmnd, tau);
            if refined_tau > 0.0 {
                return Some(sample_rate / refined_tau);
            }
            return None;
        }
        tau += 1;
    }

    // Fallback: accept global minimum only if strongly periodic (< 0.25).
    let mut best_tau = min_tau;
    let mut best_val = cmnd[min_tau];
    for (t, &val) in cmnd.iter().enumerate().take(limit).skip(min_tau + 1) {
        if val < best_val {
            best_val = val;
            best_tau = t;
        }
    }
    if best_val < 0.25 {
        let refined = parabolic_interpolate(cmnd, best_tau);
        if refined > 0.0 {
            return Some(sample_rate / refined);
        }
    }
    None
}

fn parabolic_interpolate(values: &[f32], idx: usize) -> f32 {
    if idx == 0 || idx + 1 >= values.len() {
        return idx as f32;
    }
    let x0 = values[idx - 1];
    let x1 = values[idx];
    let x2 = values[idx + 1];
    let denom = 2.0 * (2.0 * x1 - x2 - x0);
    if denom.abs() < 1e-12 {
        idx as f32
    } else {
        idx as f32 + (x2 - x0) / denom
    }
}

/// Compute the perceptually weighted **Musical Pitch Center** of a note blob.
///
/// Mirrors how human hearing judges note intonation:
/// 1. Tapers attack scoops (first ~15%) and release tails (last ~10%) on sustained notes.
/// 2. Down-weights high-slope pitch glides (`exp(-0.5 * (dp / sigma)^2)`) so vocal
///    scoops and portamento transitions do not pull the perceived center off-pitch.
/// 3. Weights each frame by `rms * harmonicity^2` so clear voiced tone dominates breathy edges.
/// 4. Computes the weighted median followed by a Huber-trimmed weighted mean around it.
#[must_use]
pub fn compute_musical_pitch_center(frames: &[PitchFrameSample]) -> f32 {
    const SLOPE_SIGMA_ST: f32 = 0.08;
    const HUBER_DELTA: f32 = 0.35;
    const MAX_DEV: f32 = 0.85;

    let n = frames.len();
    if n == 0 {
        return 69.0;
    }
    if n == 1 {
        return frames[0].midi;
    }

    let mut weighted: Vec<(f32, f32)> = Vec::with_capacity(n);

    for i in 0..n {
        let p = frames[i].midi;
        let dp = if i == 0 {
            (frames[1].midi - p).abs()
        } else if i + 1 == n {
            (p - frames[i - 1].midi).abs()
        } else {
            0.5 * (frames[i + 1].midi - frames[i - 1].midi).abs()
        };

        // Body window: taper first 15% (scoop) and last 10% (tail) when note has enough frames.
        let body_w = if n >= 8 {
            let pos = i as f32 / (n - 1) as f32;
            let attack_w = if pos < 0.15 {
                let t = pos / 0.15;
                0.05 + 0.95 * (0.5 - 0.5 * (std::f32::consts::PI * t).cos())
            } else {
                1.0
            };
            let release_w = if pos > 0.90 {
                let t = (1.0 - pos) / 0.10;
                0.05 + 0.95 * (0.5 - 0.5 * (std::f32::consts::PI * t).cos())
            } else {
                1.0
            };
            attack_w.min(release_w)
        } else {
            1.0
        };

        let slope_ratio = dp / SLOPE_SIGMA_ST;
        let slope_w = (-0.5 * slope_ratio * slope_ratio).exp().max(0.01);
        let harm = frames[i].harmonicity.clamp(0.05, 1.0);
        let energy_w = frames[i].rms.max(1e-4) * harm * harm;
        let w = body_w * slope_w * energy_w;
        weighted.push((p, w));
    }

    // Step 1: Weighted median (immune to outliers and octave glitches).
    weighted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total_w: f32 = weighted.iter().map(|&(_, w)| w).sum();
    if total_w <= 1e-12 {
        return weighted[n / 2].0;
    }

    let half_w = 0.5 * total_w;
    let mut acc = 0.0_f32;
    let mut w_median = weighted[n / 2].0;
    for &(p, w) in &weighted {
        acc += w;
        if acc >= half_w {
            w_median = p;
            break;
        }
    }

    // Step 2: Huber-trimmed weighted mean around the weighted median.
    let mut num = 0.0_f32;
    let mut den = 0.0_f32;
    for &(p, w) in &weighted {
        let dev = (p - w_median).abs();
        if dev > MAX_DEV {
            continue;
        }
        let huber = if dev <= HUBER_DELTA {
            1.0
        } else {
            HUBER_DELTA / dev
        };
        let eff_w = w * huber;
        num += p * eff_w;
        den += eff_w;
    }

    if den > 1e-12 { num / den } else { w_median }
}

/// Convenience helper converting Hz directly to MIDI while clamping invalid values.
#[must_use]
pub fn valid_midi_from_hz(hz: f32) -> Option<f32> {
    let midi = hz_to_midi(hz);
    if midi.is_finite() && (24.0..=108.0).contains(&midi) {
        Some(midi)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn musical_pitch_center_ignores_attack_scoop_and_tail_droop() {
        let total_frames = 100usize;
        let mut samples = Vec::with_capacity(total_frames);
        for i in 0..total_frames {
            let frac = i as f32 / (total_frames - 1) as f32;
            let (midi, harm) = if frac < 0.15 {
                // 2.5-semitone upward vocal scoop into A4 (69.0)
                let t = frac / 0.15;
                (66.5 + 2.5 * t, 0.75)
            } else if frac > 0.90 {
                // Breathier downward tail droop
                let t = (frac - 0.90) / 0.10;
                (69.0 - 0.8 * t, 0.45)
            } else {
                // Stable body around A4 (69.0) with natural +/-15 cent vibrato
                let vib = 0.15 * (TAU * 5.0 * frac).sin();
                (69.0 + vib, 0.95)
            };
            samples.push(PitchFrameSample {
                midi,
                rms: 0.45,
                harmonicity: harm,
            });
        }

        let naive_mean: f32 = samples.iter().map(|s| s.midi).sum::<f32>() / total_frames as f32;
        let musical_center = compute_musical_pitch_center(&samples);

        assert!(
            (musical_center - 69.0).abs() < 0.08,
            "expected perceived pitch center within ±0.08 st of 69.0, got {musical_center} (naive mean was {naive_mean})"
        );
        assert!(
            (musical_center - 69.0).abs() < (naive_mean - 69.0).abs(),
            "musical pitch center should beat naive mean on scooped vocals"
        );
    }
}

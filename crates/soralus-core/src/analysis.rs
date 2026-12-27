use crate::model::{AudioSourceData, NoteBlob};

/// Configuration parameters for YIN fundamental-frequency detection and note segmentation.
#[derive(Clone, Copy, Debug)]
pub struct AnalysisConfig {
    /// Analysis window length in samples (power of two recommended).
    pub window_size: usize,
    /// Hop size between consecutive analysis frames in samples.
    pub hop_size: usize,
    /// Minimum detectable pitch in Hz.
    pub min_hz: f32,
    /// Maximum detectable pitch in Hz.
    pub max_hz: f32,
    /// YIN cumulative mean normalized difference threshold (`0.10..=0.25`).
    pub yin_threshold: f32,
    /// Minimum RMS amplitude for a frame to be considered voiced.
    pub silence_rms: f32,
    /// Minimum pitch jump (in semitones) that splits adjacent notes.
    pub note_split_semitones: f32,
    /// Minimum note duration in milliseconds to discard transient glitches.
    pub min_note_ms: f32,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self {
            window_size: 2048,
            hop_size: 256,
            min_hz: 65.0,
            max_hz: 1400.0,
            yin_threshold: 0.16,
            silence_rms: 0.008,
            note_split_semitones: 0.75,
            min_note_ms: 45.0,
        }
    }
}

/// Analyze an [`AudioSourceData`] off-thread and segment it into editable [`NoteBlob`]s.
/// Calls `on_progress` with values in `0.0..=1.0`.
pub fn analyze_audio_source(
    source: &AudioSourceData,
    config: AnalysisConfig,
    mut on_progress: impl FnMut(f32),
) -> Vec<NoteBlob> {
    let total_samples = source.num_samples();
    if total_samples < config.window_size || source.num_channels() == 0 {
        on_progress(1.0);
        return Vec::new();
    }

    // Mix down to mono for fundamental pitch tracking.
    let num_ch = source.num_channels() as f32;
    let mut mono = vec![0.0_f32; total_samples];
    for ch in source.channels.iter() {
        for (dst, &s) in mono.iter_mut().zip(ch.iter()) {
            *dst += s / num_ch;
        }
    }

    let sr = source.sample_rate as f32;
    let min_tau = ((sr / config.max_hz).floor() as usize).max(2);
    let max_tau = ((sr / config.min_hz).ceil() as usize).min(config.window_size / 2);
    if min_tau >= max_tau {
        on_progress(1.0);
        return Vec::new();
    }

    let num_frames = (total_samples - config.window_size) / config.hop_size + 1;
    let mut frames: Vec<Option<(f32, f32)>> = Vec::with_capacity(num_frames);
    let mut diff = vec![0.0_f32; max_tau + 1];
    let mut cmnd = vec![0.0_f32; max_tau + 1];

    for frame_idx in 0..num_frames {
        let start = frame_idx * config.hop_size;
        let window = &mono[start..start + config.window_size];

        let rms = compute_rms(window);
        if rms < config.silence_rms {
            frames.push(None);
        } else if let Some(hz) = yin_pitch_hz(
            window,
            sr,
            min_tau,
            max_tau,
            config.yin_threshold,
            &mut diff,
            &mut cmnd,
        ) {
            let midi = hz_to_midi(hz);
            if midi.is_finite() && (24.0..=108.0).contains(&midi) {
                frames.push(Some((midi, rms)));
            } else {
                frames.push(None);
            }
        } else {
            frames.push(None);
        }

        if frame_idx % 32 == 0 || frame_idx + 1 == num_frames {
            on_progress(((frame_idx + 1) as f32 / num_frames.max(1) as f32).clamp(0.0, 1.0));
        }
    }

    segment_frames_into_blobs(source.id, &frames, source.sample_rate, config)
}

fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&x| x * x).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

fn yin_pitch_hz(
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

    // Find the first local minimum below threshold starting at min_tau.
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

    // Fallback: accept the global minimum if strongly periodic (< 0.25).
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

#[must_use]
fn hz_to_midi(hz: f32) -> f32 {
    69.0 + 12.0 * (hz / 440.0).log2()
}

fn segment_frames_into_blobs(
    source_id: u64,
    frames: &[Option<(f32, f32)>],
    sample_rate: f64,
    config: AnalysisConfig,
) -> Vec<NoteBlob> {
    let min_frames = ((f64::from(config.min_note_ms) / 1000.0) * sample_rate
        / config.hop_size as f64)
        .ceil()
        .max(2.0) as usize;

    let mut blobs = Vec::new();
    let mut next_id: u64 = 1;
    let mut seg_start: Option<usize> = None;
    let mut seg_pitches: Vec<f32> = Vec::new();
    let mut seg_rms_peak: f32 = 0.0;
    let mut unvoiced_gap: usize = 0;

    let flush = |blobs: &mut Vec<NoteBlob>,
                 next_id: &mut u64,
                 start_frame: usize,
                 pitches: &[f32],
                 rms_peak: f32| {
        if pitches.len() < min_frames {
            return;
        }
        let mut sorted = pitches.to_vec();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median_midi = sorted[sorted.len() / 2];

        let start_sample = start_frame * config.hop_size;
        let duration_samples = (pitches.len() * config.hop_size).max(config.hop_size);
        blobs.push(NoteBlob {
            id: *next_id,
            source_id,
            start_sample,
            duration_samples,
            detected_midi: median_midi,
            pitch_offset_semitones: 0.0,
            fine_cents: 0.0,
            time_offset_samples: 0,
            gain_db: 0.0,
            rms_level: (rms_peak * 2.5).clamp(0.15, 1.0),
            pitch_contour: pitches.to_vec(),
        });
        *next_id += 1;
    };

    for (idx, frame) in frames.iter().enumerate() {
        match *frame {
            Some((midi, rms)) => {
                if let Some(start) = seg_start {
                    let running_ref = seg_pitches[seg_pitches.len() / 2];
                    let pitch_jumped = (midi - running_ref).abs() > config.note_split_semitones;
                    if pitch_jumped {
                        flush(&mut blobs, &mut next_id, start, &seg_pitches, seg_rms_peak);
                        seg_start = Some(idx);
                        seg_pitches.clear();
                        seg_pitches.push(midi);
                        seg_rms_peak = rms;
                    } else {
                        seg_pitches.push(midi);
                        seg_rms_peak = seg_rms_peak.max(rms);
                    }
                    unvoiced_gap = 0;
                } else {
                    seg_start = Some(idx);
                    seg_pitches.clear();
                    seg_pitches.push(midi);
                    seg_rms_peak = rms;
                    unvoiced_gap = 0;
                }
            }
            None => {
                if let Some(start) = seg_start {
                    unvoiced_gap += 1;
                    // Allow a 1-frame voiced dropout without splitting a sustained note.
                    if unvoiced_gap >= 2 {
                        flush(&mut blobs, &mut next_id, start, &seg_pitches, seg_rms_peak);
                        seg_start = None;
                        seg_pitches.clear();
                        seg_rms_peak = 0.0;
                        unvoiced_gap = 0;
                    }
                }
            }
        }
    }

    if let Some(start) = seg_start {
        flush(&mut blobs, &mut next_id, start, &seg_pitches, seg_rms_peak);
    }

    blobs
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn sine_wave(hz: f32, sr: f64, duration_s: f64) -> Vec<f32> {
        let len = (sr * duration_s) as usize;
        (0..len)
            .map(|i| 0.5 * (TAU * hz * (i as f32) / (sr as f32)).sin())
            .collect()
    }

    #[test]
    fn yin_detects_a4_440hz() {
        let sr = 48_000.0;
        let samples = sine_wave(440.0, sr, 0.5);
        let source = AudioSourceData::new(1, "A4".to_string(), sr, vec![samples]);
        let mut last_progress = 0.0_f32;
        let blobs = analyze_audio_source(&source, AnalysisConfig::default(), |p| {
            last_progress = p;
        });

        assert!((last_progress - 1.0).abs() < 1e-5);
        assert_eq!(blobs.len(), 1, "expected 1 sustained note blob");
        assert!(
            (blobs[0].detected_midi - 69.0).abs() < 0.15,
            "expected A4 (69.0), got {}",
            blobs[0].detected_midi
        );
    }

    #[test]
    fn segments_multi_note_melody_into_distinct_blobs() {
        let sr = 48_000.0;
        let mut melody = Vec::new();
        // C4 (261.63 Hz), silence, E4 (329.63 Hz), silence, G4 (392.00 Hz)
        melody.extend(sine_wave(261.63, sr, 0.35));
        melody.extend(vec![0.0; (sr * 0.08) as usize]);
        melody.extend(sine_wave(329.63, sr, 0.35));
        melody.extend(vec![0.0; (sr * 0.08) as usize]);
        melody.extend(sine_wave(392.00, sr, 0.35));

        let source = AudioSourceData::new(2, "Triad".to_string(), sr, vec![melody]);
        let blobs = analyze_audio_source(&source, AnalysisConfig::default(), |_| {});

        assert_eq!(blobs.len(), 3, "expected 3 distinct blobs, got {blobs:?}");
        assert!((blobs[0].detected_midi - 60.0).abs() < 0.2);
        assert!((blobs[1].detected_midi - 64.0).abs() < 0.2);
        assert!((blobs[2].detected_midi - 67.0).abs() < 0.2);
    }

    #[test]
    fn silence_and_short_buffers_produce_zero_blobs() {
        let silent = AudioSourceData::new(3, "Silence".into(), 48_000.0, vec![vec![0.0; 24_000]]);
        assert_eq!(
            analyze_audio_source(&silent, AnalysisConfig::default(), |_| {}).len(),
            0
        );

        let tiny = AudioSourceData::new(4, "Tiny".into(), 48_000.0, vec![vec![0.5; 512]]);
        assert_eq!(
            analyze_audio_source(&tiny, AnalysisConfig::default(), |_| {}).len(),
            0
        );
    }
}

//! Percussive algorithm: spectral-flux + high-frequency content (HFC) onset detection
//! with transient-preserving rhythmic blob segmentation.

use crate::analysis::{AnalysisConfig, AnalysisResult};
use crate::dsp::fft::{Complex32, Radix2Fft, hann_window};
use crate::dsp::spectral::analyze_zero_phase_frame;
use crate::dsp::{compute_rms, mix_to_mono};
use crate::model::{AudioSourceData, BlobKind, NoteBlob, NoteSeparation, SeparationKind};

const PERC_FFT_SIZE: usize = 1024;
const PERC_HOP_SIZE: usize = 256;

/// Analyze a percussive/rhythmic [`AudioSourceData`] into transient-preserving [`NoteBlob`]s.
#[allow(clippy::too_many_lines)]
pub fn analyze_percussive(
    source: &AudioSourceData,
    config: AnalysisConfig,
    mut on_progress: impl FnMut(f32),
) -> AnalysisResult {
    let total_samples = source.num_samples();
    let num_channels = source.num_channels();
    if total_samples < PERC_FFT_SIZE || num_channels == 0 {
        on_progress(1.0);
        return AnalysisResult {
            blobs: Vec::new(),
            separations: Vec::new(),
            residual: source.channels.as_ref().clone(),
            sibilance_regions: Vec::new(),
        };
    }

    let sr = source.sample_rate as f32;
    let mono = mix_to_mono(&source.channels);
    let fft = Radix2Fft::new(PERC_FFT_SIZE);
    let window = hann_window(PERC_FFT_SIZE);
    let win_sum: f32 = window.iter().sum();
    let num_frames = (total_samples - PERC_FFT_SIZE) / PERC_HOP_SIZE + 1;
    let mut scratch = vec![Complex32::ZERO; PERC_FFT_SIZE];

    let mut prev_mags = vec![0.0_f32; PERC_FFT_SIZE / 2 + 1];
    let mut odf = vec![0.0_f32; num_frames];
    let mut frame_rms = vec![0.0_f32; num_frames];
    let mut frame_centroid = vec![0.0_f32; num_frames];

    let bin_hz = sr / PERC_FFT_SIZE as f32;

    for frame_idx in 0..num_frames {
        let start = frame_idx * PERC_HOP_SIZE;
        let win_slice = &mono[start..start + PERC_FFT_SIZE];
        let rms = compute_rms(win_slice);
        frame_rms[frame_idx] = rms;

        let spec = analyze_zero_phase_frame(win_slice, &window, win_sum, &fft, &mut scratch);

        let mut flux = 0.0_f32;
        let mut hfc = 0.0_f32;
        let mut w_hz = 0.0_f32;
        let mut m_sum = 0.0_f32;
        for (k, &m) in spec.mags.iter().enumerate().skip(1) {
            let diff = (m - prev_mags[k]).max(0.0);
            let k_weight = 1.0 + (k as f32 / spec.mags.len() as f32) * 2.0;
            flux += diff * k_weight;
            hfc += m * k_weight;
            w_hz += k as f32 * bin_hz * m;
            m_sum += m;
        }
        prev_mags.copy_from_slice(&spec.mags);

        odf[frame_idx] = flux + 0.15 * hfc;
        frame_centroid[frame_idx] = if m_sum > 1e-9 { w_hz / m_sum } else { 1000.0 };

        if frame_idx % 32 == 0 || frame_idx + 1 == num_frames {
            on_progress(((frame_idx + 1) as f32 / num_frames.max(1) as f32).clamp(0.0, 1.0));
        }
    }

    // Adaptive local-median onset peak picking with minimum inter-onset spacing.
    let min_gap_frames = ((f64::from(config.min_note_ms.max(45.0)) / 1000.0) * source.sample_rate
        / PERC_HOP_SIZE as f64)
        .ceil()
        .max(4.0) as usize;
    let peak_odf = odf.iter().copied().fold(0.0_f32, f32::max);
    let abs_floor = (peak_odf * 0.12).max(config.silence_rms * 2.5);

    let mut onset_frames: Vec<usize> = Vec::new();
    let mut local_buf = Vec::with_capacity(13);

    for i in 0..num_frames {
        if frame_rms[i] < config.silence_rms {
            continue;
        }
        let prev = if i > 0 { odf[i - 1] } else { 0.0 };
        let next = if i + 1 < num_frames { odf[i + 1] } else { 0.0 };
        if odf[i] < prev || odf[i] <= next {
            continue;
        }

        local_buf.clear();
        let lo = i.saturating_sub(6);
        let hi = (i + 6).min(num_frames - 1);
        local_buf.extend_from_slice(&odf[lo..=hi]);
        local_buf.sort_by(f32::total_cmp);
        let local_med = local_buf[local_buf.len() / 2];
        let thresh = (local_med * 1.85 + abs_floor * 0.5).max(abs_floor);

        if odf[i] >= thresh {
            let spaced = onset_frames
                .last()
                .is_none_or(|&last| i >= last + min_gap_frames);
            if spaced {
                onset_frames.push(i);
            }
        }
    }

    // Build percussive blobs; backtrack each onset slightly so the razor-sharp attack is preserved.
    let mut blobs = Vec::with_capacity(onset_frames.len());
    let mut covered = vec![false; total_samples];

    for (idx, &onset_f) in onset_frames.iter().enumerate() {
        let approx_start = onset_f * PERC_HOP_SIZE;
        let backtrack = approx_start.saturating_sub(PERC_HOP_SIZE);
        let mut refined_start = approx_start;
        // Find the first sample exceeding 10% of the local transient peak.
        let search_end = (approx_start + PERC_FFT_SIZE).min(total_samples);
        let local_peak = mono[backtrack..search_end]
            .iter()
            .fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        let knee = local_peak * 0.08;
        for (offset, &s) in mono[backtrack..search_end].iter().enumerate() {
            if s.abs() >= knee {
                refined_start = (backtrack + offset).saturating_sub(16);
                break;
            }
        }

        let next_onset_sample = onset_frames.get(idx + 1).map_or(total_samples, |&nf| {
            (nf * PERC_HOP_SIZE).saturating_sub(PERC_HOP_SIZE / 2)
        });

        // Trim trailing silence within this hit's window.
        let mut end_sample = next_onset_sample.min(total_samples);
        let end_frame = (end_sample / PERC_HOP_SIZE).min(num_frames);
        let mut last_active_frame = onset_f + 2;
        for (f, &r) in frame_rms.iter().enumerate().take(end_frame).skip(onset_f) {
            if r >= config.silence_rms * 0.45 {
                last_active_frame = f + 1;
            }
        }
        end_sample =
            end_sample.min((last_active_frame * PERC_HOP_SIZE + PERC_HOP_SIZE).min(total_samples));
        if end_sample <= refined_start + 64 {
            continue;
        }

        let duration_samples = end_sample - refined_start;
        let centroid = frame_centroid[onset_f].clamp(150.0, 8000.0);
        // Map spectral centroid smoothly onto MIDI 48 (C3) .. 72 (C5) for visual lane clarity.
        let visual_midi = 48.0 + 24.0 * ((centroid / 150.0).ln() / (8000.0_f32 / 150.0).ln());
        let rms_peak = frame_rms[onset_f..end_frame.min(onset_f + 6)]
            .iter()
            .copied()
            .fold(0.0_f32, f32::max);

        for flag in &mut covered[refined_start..end_sample] {
            *flag = true;
        }

        blobs.push(NoteBlob {
            id: (blobs.len() + 1) as u64,
            source_id: source.id,
            start_sample: refined_start,
            duration_samples,
            detected_midi: visual_midi,
            pitch_offset_semitones: 0.0,
            fine_cents: 0.0,
            formant_shift_semitones: 0.0,
            time_offset_samples: 0,
            end_offset_samples: 0,
            gain_db: 0.0,
            muted: false,
            rms_level: (rms_peak * 2.5).clamp(0.25, 1.0),
            sibilance_ratio: 0.0,
            kind: BlobKind::Percussive,
            pitch_contour: vec![visual_midi; 4],
            harmonic_track: None,
        });
    }

    // Residual holds audio strictly outside percussive hit slices (room floor).
    let mut residual = vec![vec![0.0_f32; total_samples]; num_channels];
    for ch in 0..num_channels {
        let src_ch = &source.channels[ch];
        let res_ch = &mut residual[ch];
        for i in 0..total_samples {
            if !covered[i] {
                res_ch[i] = src_ch[i];
            }
        }
    }

    // Percussive algorithm: all consecutive separations start Hard, and can be switched to Soft.
    let mut separations = Vec::with_capacity(blobs.len().saturating_sub(1));
    for pair in blobs.windows(2) {
        separations.push(NoteSeparation {
            left_blob_id: pair[0].id,
            right_blob_id: pair[1].id,
            kind: SeparationKind::Hard,
            can_be_soft: true,
        });
    }

    AnalysisResult {
        blobs,
        separations,
        residual,
        sibilance_regions: Vec::new(),
    }
}

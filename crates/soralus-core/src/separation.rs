//! Note separation engine: split, move, merge, soft/hard type switching,
//! automatic note separation ("Separate Note"), and vibrato/trill slicing
//! ("Separate Notes as Trills").

use crate::dsp::fft::{Complex32, Radix2Fft, hann_window};
use crate::dsp::pitch::{PitchFrameSample, compute_musical_pitch_center};
use crate::dsp::spectral::analyze_zero_phase_frame;
use crate::dsp::{compute_rms, hz_to_midi, mix_to_mono};
use crate::model::{
    AlgorithmMode, AudioModificationData, AudioModificationId, AudioSourceData, BlobKind,
    HarmonicFrame, HarmonicTrack, NoteBlob, NoteBlobId, NoteSeparation, SeparationKind,
};
use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::sync::Arc;

/// Minimum number of harmonic analysis frames required on each side of a split.
const MIN_HARMONIC_FRAMES: usize = 2;
/// Minimum sample duration on each side of a non-harmonic (percussive) split.
const MIN_PERCUSSIVE_SAMPLES: usize = 256;
/// Minimum peak-to-valley pitch swing (in semitones) required for "Separate Notes as Trills".
const TRILL_MIN_SWING_SEMITONES: f32 = 0.35;
/// Minimum frame distance between consecutive trill extrema.
const TRILL_MIN_EXTREMUM_GAP_FRAMES: usize = 3;

/// Continuous cumulative Hann window CDF in `[0.0, 1.0]`.
///
/// Matches `cola_blob_envelope` in `synth.rs` and satisfies `w(u) + (1 - w(u)) == 1.0`
/// identically so splitting `orig_harmonic_channels` preserves bit-transparent identity playback.
#[inline]
fn cola_cdf(u: f64) -> f32 {
    let clamped = u.clamp(0.0, 1.0);
    (clamped - (TAU * clamped).sin() / TAU).clamp(0.0, 1.0) as f32
}

/// Allocate the next unique [`NoteBlobId`] on `source`.
fn alloc_blob_id(source: &mut AudioSourceData) -> NoteBlobId {
    let max_existing = source
        .detected_blobs
        .iter()
        .map(|b| b.id)
        .max()
        .unwrap_or(0);
    if source.next_blob_id <= max_existing {
        source.next_blob_id = max_existing + 1;
    }
    let id = source.next_blob_id;
    source.next_blob_id += 1;
    id
}

/// Recompute perceptual musical pitch center (`detected_midi`) and normalized `rms_level`
/// from a harmonic track and/or pitch contour.
fn recompute_harmonic_pitch_and_rms(
    frames: &[HarmonicFrame],
    contour: &[f32],
    fallback_midi: f32,
    fallback_rms: f32,
) -> (f32, f32) {
    let mut samples = Vec::new();
    let mut rms_peak = 0.0_f32;

    if !frames.is_empty() {
        samples.reserve(frames.len());
        for (idx, fr) in frames.iter().enumerate() {
            let harm_rms = fr.amplitudes.iter().map(|&a| a * a).sum::<f32>().sqrt();
            rms_peak = rms_peak.max(harm_rms);
            let midi = if fr.f0_hz > 20.0 {
                hz_to_midi(fr.f0_hz)
            } else if let Some(&c) = contour.get(idx) {
                c
            } else {
                continue;
            };
            if midi.is_finite() {
                samples.push(PitchFrameSample {
                    midi,
                    rms: harm_rms.max(0.05),
                    harmonicity: fr.voiced_weight.clamp(0.15, 1.0),
                });
            }
        }
    } else if !contour.is_empty() {
        samples.reserve(contour.len());
        for &m in contour {
            if m.is_finite() {
                samples.push(PitchFrameSample {
                    midi: m,
                    rms: 0.4,
                    harmonicity: 0.9,
                });
            }
        }
    }

    let midi = if samples.is_empty() {
        fallback_midi
    } else {
        compute_musical_pitch_center(&samples)
    };
    let rms_level = if rms_peak > 1e-4 {
        (rms_peak * 2.5).clamp(0.15, 1.0)
    } else {
        fallback_rms
    };
    (midi, rms_level)
}

/// Recompute visual MIDI centroid and RMS level for a percussive sample range.
fn recompute_percussive_centroid_and_rms(
    source: &AudioSourceData,
    start_sample: usize,
    duration_samples: usize,
    fallback_midi: f32,
    fallback_rms: f32,
) -> (f32, f32) {
    let total = source.num_samples();
    if total == 0 || duration_samples < 64 {
        return (fallback_midi, fallback_rms);
    }
    let start = start_sample.min(total);
    let end = (start_sample + duration_samples).min(total);
    if end <= start + 32 {
        return (fallback_midi, fallback_rms);
    }
    let mono = mix_to_mono(&source.channels);
    let slice = &mono[start..end];
    let rms = compute_rms(slice);
    let rms_level = if rms > 1e-5 {
        (rms * 2.5).clamp(0.25, 1.0)
    } else {
        fallback_rms
    };

    let fft_size = 1024usize.min(slice.len().next_power_of_two() / 2).max(128);
    if slice.len() < fft_size {
        return (fallback_midi, rms_level);
    }
    let fft = Radix2Fft::new(fft_size);
    let window = hann_window(fft_size);
    let win_sum: f32 = window.iter().sum();
    let mut scratch = vec![Complex32::ZERO; fft_size];
    let spec = analyze_zero_phase_frame(&slice[..fft_size], &window, win_sum, &fft, &mut scratch);
    let bin_hz = source.sample_rate as f32 / fft_size as f32;
    let mut w_hz = 0.0_f32;
    let mut m_sum = 0.0_f32;
    for (k, &m) in spec.mags.iter().enumerate().skip(1) {
        w_hz += k as f32 * bin_hz * m;
        m_sum += m;
    }
    let centroid = if m_sum > 1e-9 {
        (w_hz / m_sum).clamp(150.0, 8000.0)
    } else {
        1000.0
    };
    let visual_midi = 48.0 + 24.0 * ((centroid / 150.0).ln() / (8000.0_f32 / 150.0).ln());
    (visual_midi, rms_level)
}

/// Partition `orig_harmonic_channels` cleanly at `split_offset = k * hop_size` using the
/// exact cumulative-Hann COLA partition mask so `left + right == orig` to machine precision.
fn split_harmonic_channels(
    orig: &[Vec<f32>],
    split_offset: usize,
    left_dur: usize,
    right_dur: usize,
    window_size: usize,
) -> (Vec<Vec<f32>>, Vec<Vec<f32>>) {
    let mut left_all = Vec::with_capacity(orig.len());
    let mut right_all = Vec::with_capacity(orig.len());
    let win_f = window_size.max(1) as f64;

    for ch in orig {
        let mut left = vec![0.0_f32; left_dur];
        let mut right = vec![0.0_f32; right_dur];

        let left_copy = left_dur.min(ch.len());
        for (i, slot) in left.iter_mut().take(left_copy).enumerate() {
            if i < split_offset {
                *slot = ch[i];
            } else {
                let u = (i - split_offset) as f64 / win_f;
                *slot = ch[i] * (1.0 - cola_cdf(u));
            }
        }

        for (j, slot) in right.iter_mut().enumerate() {
            let src_i = split_offset + j;
            if src_i >= ch.len() {
                break;
            }
            if j < window_size {
                let u = j as f64 / win_f;
                *slot = ch[src_i] * cola_cdf(u);
            } else {
                *slot = ch[src_i];
            }
        }

        left_all.push(left);
        right_all.push(right);
    }

    (left_all, right_all)
}

/// Overlap-add two harmonic channel buffers back into a single combined buffer.
fn merge_harmonic_channels(
    left: &[Vec<f32>],
    right: &[Vec<f32>],
    right_offset: usize,
    total_dur: usize,
) -> Vec<Vec<f32>> {
    let num_ch = left.len().max(right.len());
    let mut out = vec![vec![0.0_f32; total_dur]; num_ch];
    for (ch, out_ch) in out.iter_mut().enumerate() {
        if let Some(lch) = left.get(ch) {
            let n = lch.len().min(total_dur);
            out_ch[..n].copy_from_slice(&lch[..n]);
        }
        if let Some(rch) = right.get(ch) {
            for (j, &v) in rch.iter().enumerate() {
                let dst = right_offset + j;
                if dst < total_dur {
                    out_ch[dst] += v;
                }
            }
        }
    }
    out
}

/// Sort `detected_blobs` chronologically by logical start sample then ID.
fn sort_blobs(source: &mut AudioSourceData) {
    source.detected_blobs.sort_by(|a, b| {
        a.logical_start_sample()
            .cmp(&b.logical_start_sample())
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Internal pure split of a [`NoteBlob`] into `(left, right)` using explicit IDs.
#[allow(clippy::too_many_lines)]
fn split_single_blob_raw(
    source: &AudioSourceData,
    blob: &NoteBlob,
    split_sample: usize,
    left_id: NoteBlobId,
    right_id: NoteBlobId,
) -> Option<(NoteBlob, NoteBlob)> {
    if let Some(track) = blob.harmonic_track.as_ref() {
        let num_frames = track.frames.len();
        if num_frames < MIN_HARMONIC_FRAMES * 2 {
            return None;
        }
        let hop = track.hop_size.max(1);
        let win = track.window_size;
        let half_win = win / 2;
        let logical_start = blob.start_sample + half_win;
        let logical_end = logical_start + num_frames * hop;
        if split_sample <= logical_start || split_sample >= logical_end {
            return None;
        }

        let raw_k = ((split_sample - logical_start) as f64 / hop as f64).round() as usize;
        if raw_k < MIN_HARMONIC_FRAMES || raw_k + MIN_HARMONIC_FRAMES > num_frames {
            return None;
        }
        let k = raw_k;
        let split_offset = k * hop;
        let left_dur = (split_offset + win).min(blob.duration_samples).max(hop);
        let right_start = blob.start_sample + split_offset;
        let right_dur = blob.duration_samples.saturating_sub(split_offset).max(hop);

        let left_frames = track.frames[..k].to_vec();
        let right_frames = track.frames[k..].to_vec();

        let contour_split = if blob.pitch_contour.len() == num_frames {
            k
        } else {
            ((blob.pitch_contour.len() as f64) * (k as f64 / num_frames as f64))
                .round()
                .clamp(1.0, blob.pitch_contour.len().saturating_sub(1) as f64) as usize
        };
        let (left_contour, right_contour) = if blob.pitch_contour.len() >= 2 {
            (
                blob.pitch_contour[..contour_split].to_vec(),
                blob.pitch_contour[contour_split..].to_vec(),
            )
        } else {
            (blob.pitch_contour.clone(), blob.pitch_contour.clone())
        };

        let (left_midi, left_rms) = recompute_harmonic_pitch_and_rms(
            &left_frames,
            &left_contour,
            blob.detected_midi,
            blob.rms_level,
        );
        let (right_midi, right_rms) = recompute_harmonic_pitch_and_rms(
            &right_frames,
            &right_contour,
            blob.detected_midi,
            blob.rms_level,
        );

        let (left_harm, right_harm) = split_harmonic_channels(
            &track.orig_harmonic_channels,
            split_offset,
            left_dur,
            right_dur,
            win,
        );

        let left_track = Arc::new(HarmonicTrack {
            hop_size: hop,
            window_size: win,
            sample_rate: track.sample_rate,
            frames: left_frames,
            orig_harmonic_channels: left_harm,
        });
        let right_track = Arc::new(HarmonicTrack {
            hop_size: hop,
            window_size: win,
            sample_rate: track.sample_rate,
            frames: right_frames,
            orig_harmonic_channels: right_harm,
        });

        let mut left = blob.clone();
        left.id = left_id;
        left.duration_samples = left_dur;
        left.detected_midi = left_midi;
        left.rms_level = left_rms;
        left.pitch_contour = left_contour;
        left.harmonic_track = Some(left_track);

        let mut right = blob.clone();
        right.id = right_id;
        right.start_sample = right_start;
        right.duration_samples = right_dur;
        right.detected_midi = right_midi;
        right.rms_level = right_rms;
        right.pitch_contour = right_contour;
        right.harmonic_track = Some(right_track);

        Some((left, right))
    } else {
        // Non-harmonic (Percussive or contour-only) blob.
        let min_side = MIN_PERCUSSIVE_SAMPLES;
        if blob.duration_samples < min_side * 2 {
            return None;
        }
        let start = blob.start_sample;
        let end = blob.start_sample + blob.duration_samples;
        if split_sample < start + min_side || split_sample + min_side > end {
            return None;
        }

        let left_dur = split_sample - start;
        let right_dur = end - split_sample;
        let frac = left_dur as f64 / blob.duration_samples.max(1) as f64;

        let (left_contour, right_contour) = if blob.pitch_contour.len() >= 2 {
            let idx = (blob.pitch_contour.len() as f64 * frac)
                .round()
                .clamp(1.0, (blob.pitch_contour.len() - 1) as f64) as usize;
            (
                blob.pitch_contour[..idx].to_vec(),
                blob.pitch_contour[idx..].to_vec(),
            )
        } else {
            (blob.pitch_contour.clone(), blob.pitch_contour.clone())
        };

        let (left_midi, left_rms, right_midi, right_rms) = if blob.kind == BlobKind::Percussive {
            let (lm, lr) = recompute_percussive_centroid_and_rms(
                source,
                start,
                left_dur,
                blob.detected_midi,
                blob.rms_level,
            );
            let (rm, rr) = recompute_percussive_centroid_and_rms(
                source,
                split_sample,
                right_dur,
                blob.detected_midi,
                blob.rms_level,
            );
            (lm, lr, rm, rr)
        } else {
            let (lm, lr) = recompute_harmonic_pitch_and_rms(
                &[],
                &left_contour,
                blob.detected_midi,
                blob.rms_level,
            );
            let (rm, rr) = recompute_harmonic_pitch_and_rms(
                &[],
                &right_contour,
                blob.detected_midi,
                blob.rms_level,
            );
            (lm, lr, rm, rr)
        };

        let mut left = blob.clone();
        left.id = left_id;
        left.start_sample = start;
        left.duration_samples = left_dur;
        left.detected_midi = left_midi;
        left.rms_level = left_rms;
        left.pitch_contour = if blob.kind == BlobKind::Percussive {
            vec![left_midi; 4]
        } else {
            left_contour
        };

        let mut right = blob.clone();
        right.id = right_id;
        right.start_sample = split_sample;
        right.duration_samples = right_dur;
        right.detected_midi = right_midi;
        right.rms_level = right_rms;
        right.pitch_contour = if blob.kind == BlobKind::Percussive {
            vec![right_midi; 4]
        } else {
            right_contour
        };

        Some((left, right))
    }
}

/// Internal pure merge of two blobs `(left, right)` into a single blob retaining `left.id`.
fn merge_two_blobs_raw(
    source: &AudioSourceData,
    left: &NoteBlob,
    right: &NoteBlob,
) -> Option<NoteBlob> {
    if right.start_sample < left.start_sample {
        return None;
    }

    let mut merged = left.clone();
    let combined_end = (left.start_sample + left.duration_samples)
        .max(right.start_sample + right.duration_samples);
    let total_dur = combined_end.saturating_sub(left.start_sample);

    if let (Some(lt), Some(rt)) = (left.harmonic_track.as_ref(), right.harmonic_track.as_ref()) {
        let hop = lt.hop_size.max(1);
        let right_offset = right.start_sample - left.start_sample;
        let expected_right_frame = (right_offset as f64 / hop as f64).round() as usize;

        let mut frames = lt.frames.clone();
        let mut contour = left.pitch_contour.clone();
        let bridge_midi = contour.last().copied().unwrap_or(left.detected_midi);

        if expected_right_frame > frames.len() {
            let gap = expected_right_frame - frames.len();
            frames.resize(expected_right_frame, HarmonicFrame::default());
            contour.resize(contour.len() + gap, bridge_midi);
        } else if expected_right_frame < frames.len() {
            frames.truncate(expected_right_frame);
            if contour.len() > expected_right_frame {
                contour.truncate(expected_right_frame);
            }
        }
        frames.extend_from_slice(&rt.frames);
        contour.extend_from_slice(&right.pitch_contour);

        let orig_harmonic_channels = merge_harmonic_channels(
            &lt.orig_harmonic_channels,
            &rt.orig_harmonic_channels,
            right_offset,
            total_dur,
        );

        let (midi, rms) = recompute_harmonic_pitch_and_rms(
            &frames,
            &contour,
            f32::midpoint(left.detected_midi, right.detected_midi),
            left.rms_level.max(right.rms_level),
        );

        merged.duration_samples = total_dur;
        merged.detected_midi = midi;
        merged.rms_level = rms;
        merged.sibilance_ratio = f32::midpoint(left.sibilance_ratio, right.sibilance_ratio);
        merged.pitch_contour = contour;
        merged.harmonic_track = Some(Arc::new(HarmonicTrack {
            hop_size: lt.hop_size,
            window_size: lt.window_size,
            sample_rate: lt.sample_rate,
            frames,
            orig_harmonic_channels,
        }));
    } else {
        let mut contour = left.pitch_contour.clone();
        contour.extend_from_slice(&right.pitch_contour);
        let (midi, rms) = if left.kind == BlobKind::Percussive {
            recompute_percussive_centroid_and_rms(
                source,
                left.start_sample,
                total_dur,
                f32::midpoint(left.detected_midi, right.detected_midi),
                left.rms_level.max(right.rms_level),
            )
        } else {
            recompute_harmonic_pitch_and_rms(
                &[],
                &contour,
                f32::midpoint(left.detected_midi, right.detected_midi),
                left.rms_level.max(right.rms_level),
            )
        };
        merged.duration_samples = total_dur;
        merged.detected_midi = midi;
        merged.rms_level = rms;
        merged.pitch_contour = if left.kind == BlobKind::Percussive {
            vec![midi; 4]
        } else {
            contour
        };
    }

    Some(merged)
}

/// Split a single note blob at `split_sample` (in source sample coordinates).
///
/// Returns `Some((left_id, right_id))` on success. Rewires neighbor separations and
/// inserts a new `Soft` separation (or `Hard` with `can_be_soft = true` in Percussive mode).
pub fn split_blob_at_sample(
    source: &mut AudioSourceData,
    modifications: &mut BTreeMap<AudioModificationId, AudioModificationData>,
    blob_id: NoteBlobId,
    split_sample: usize,
) -> Option<(NoteBlobId, NoteBlobId)> {
    let idx = source.detected_blobs.iter().position(|b| b.id == blob_id)?;
    let orig = source.detected_blobs[idx].clone();
    let right_id = alloc_blob_id(source);

    let (left, right) = split_single_blob_raw(source, &orig, split_sample, blob_id, right_id)?;

    source.detected_blobs[idx] = left;
    source.detected_blobs.push(right);
    sort_blobs(source);

    // Rewire any outgoing separation from the original blob to start from `right_id`.
    for sep in &mut source.separations {
        if sep.left_blob_id == blob_id {
            sep.left_blob_id = right_id;
        }
    }

    let initial_kind = if source.algorithm == AlgorithmMode::Percussive {
        SeparationKind::Hard
    } else {
        SeparationKind::Soft
    };
    source.separations.push(NoteSeparation {
        left_blob_id: blob_id,
        right_blob_id: right_id,
        kind: initial_kind,
        can_be_soft: true,
    });

    // Propagate existing modification edits to the new right half cleanly.
    for m in modifications.values_mut() {
        if m.source_id != source.id {
            continue;
        }
        if let Some(orig_edit) = m.edits.get(&blob_id).cloned() {
            let mut left_edit = orig_edit.clone();
            left_edit.end_offset_samples = 0;
            let mut right_edit = orig_edit;
            right_edit.blob_id = right_id;
            m.edits.insert(blob_id, left_edit);
            m.edits.insert(right_id, right_edit);
        }
    }

    Some((blob_id, right_id))
}

/// Split multiple (typically overlapping) note blobs at the exact same `split_sample`.
pub fn split_blobs_at_sample(
    source: &mut AudioSourceData,
    modifications: &mut BTreeMap<AudioModificationId, AudioModificationData>,
    blob_ids: &[NoteBlobId],
    split_sample: usize,
) -> Vec<(NoteBlobId, NoteBlobId)> {
    let mut created = Vec::new();
    for &bid in blob_ids {
        if let Some(pair) = split_blob_at_sample(source, modifications, bid, split_sample) {
            created.push(pair);
        }
    }
    created
}

/// Remove the separation between `left_id` and `right_id` and merge them into a single blob
/// (retaining `left_id`).
pub fn merge_blobs(
    source: &mut AudioSourceData,
    modifications: &mut BTreeMap<AudioModificationId, AudioModificationData>,
    left_id: NoteBlobId,
    right_id: NoteBlobId,
) -> Option<NoteBlobId> {
    if left_id == right_id {
        return None;
    }
    let left_idx = source.detected_blobs.iter().position(|b| b.id == left_id)?;
    let right_idx = source
        .detected_blobs
        .iter()
        .position(|b| b.id == right_id)?;
    let left = source.detected_blobs[left_idx].clone();
    let right = source.detected_blobs[right_idx].clone();

    let merged = merge_two_blobs_raw(source, &left, &right)?;

    source.detected_blobs[left_idx] = merged;
    let rm_idx = source
        .detected_blobs
        .iter()
        .position(|b| b.id == right_id)?;
    source.detected_blobs.remove(rm_idx);
    sort_blobs(source);

    // Remove the separation between left and right, and rewire any separation starting at right.
    source
        .separations
        .retain(|s| !(s.left_blob_id == left_id && s.right_blob_id == right_id));
    for sep in &mut source.separations {
        if sep.left_blob_id == right_id {
            sep.left_blob_id = left_id;
        }
        if sep.right_blob_id == right_id {
            sep.right_blob_id = left_id;
        }
    }
    source
        .separations
        .retain(|s| s.left_blob_id != s.right_blob_id);

    // Clean up modification edits: adopt right's end_offset_samples onto left and drop right.
    for m in modifications.values_mut() {
        if m.source_id != source.id {
            continue;
        }
        let right_end_offset = m
            .edits
            .remove(&right_id)
            .map_or(0, |e| e.end_offset_samples);
        if let Some(left_edit) = m.edits.get_mut(&left_id) {
            left_edit.end_offset_samples = right_end_offset;
        }
    }

    Some(left_id)
}

/// Move an existing separation boundary `(left_id, right_id)` horizontally to `target_sample`,
/// recalculating both halves' pitch centers and harmonic tracks losslessly while preserving
/// both blob IDs, separation type (`Soft`/`Hard`), and user edits.
pub fn move_separation(
    source: &mut AudioSourceData,
    modifications: &mut BTreeMap<AudioModificationId, AudioModificationData>,
    left_id: NoteBlobId,
    right_id: NoteBlobId,
    target_sample: usize,
) -> bool {
    let Some(left_idx) = source.detected_blobs.iter().position(|b| b.id == left_id) else {
        return false;
    };
    let Some(right_idx) = source.detected_blobs.iter().position(|b| b.id == right_id) else {
        return false;
    };
    let left = source.detected_blobs[left_idx].clone();
    let right = source.detected_blobs[right_idx].clone();

    let Some(combined) = merge_two_blobs_raw(source, &left, &right) else {
        return false;
    };

    // Clamp target_sample inside valid interior bounds so dragging to the edge never fails.
    let (min_s, max_s) = valid_split_sample_bounds(&combined);
    if min_s >= max_s {
        return false;
    }
    let clamped_target = target_sample.clamp(min_s, max_s);

    let Some((new_left, new_right)) =
        split_single_blob_raw(source, &combined, clamped_target, left_id, right_id)
    else {
        return false;
    };

    source.detected_blobs[left_idx] = new_left;
    source.detected_blobs[right_idx] = new_right;
    sort_blobs(source);

    // Ensure edits referencing either ID remain intact (no stale end offsets at the boundary).
    for m in modifications.values_mut() {
        if m.source_id != source.id {
            continue;
        }
        if let Some(le) = m.edits.get_mut(&left_id) {
            le.end_offset_samples = 0;
        }
        let left_off = m.edits.get(&left_id).map_or(0, |e| e.time_offset_samples);
        if let Some(re) = m.edits.get_mut(&right_id)
            && left_off == 0
            && re.time_offset_samples == 0
        {
            re.time_offset_samples = 0;
        }
    }

    true
}

/// Valid inclusive `[min_split, max_split]` sample range for splitting `blob`.
#[must_use]
pub fn valid_split_sample_bounds(blob: &NoteBlob) -> (usize, usize) {
    if let Some(track) = blob.harmonic_track.as_ref() {
        let num_frames = track.frames.len();
        if num_frames < MIN_HARMONIC_FRAMES * 2 {
            return (0, 0);
        }
        let hop = track.hop_size.max(1);
        let logical_start = blob.start_sample + track.window_size / 2;
        let min_s = logical_start + MIN_HARMONIC_FRAMES * hop;
        let max_s = logical_start + (num_frames - MIN_HARMONIC_FRAMES) * hop;
        (min_s, max_s)
    } else if blob.duration_samples >= MIN_PERCUSSIVE_SAMPLES * 2 {
        (
            blob.start_sample + MIN_PERCUSSIVE_SAMPLES,
            blob.start_sample + blob.duration_samples - MIN_PERCUSSIVE_SAMPLES,
        )
    } else {
        (0, 0)
    }
}

/// Set the separation type (`Soft` or `Hard`) for `(left_id, right_id)`, enforcing the rule:
/// - `Soft` -> `Hard` is always allowed.
/// - `Hard` -> `Soft` is allowed only if `can_be_soft` is true (originally soft, or Percussive).
///
/// # Errors
/// Returns an error message if the separation does not exist or cannot be converted to `Soft`.
pub fn set_separation_kind(
    source: &mut AudioSourceData,
    left_id: NoteBlobId,
    right_id: NoteBlobId,
    target_kind: SeparationKind,
) -> Result<SeparationKind, &'static str> {
    let Some(sep) = source
        .separations
        .iter_mut()
        .find(|s| s.left_blob_id == left_id && s.right_blob_id == right_id)
    else {
        return Err("separation not found");
    };
    if target_kind == SeparationKind::Soft && !sep.can_be_soft {
        return Err("original hard separation cannot be converted to soft");
    }
    sep.kind = target_kind;
    Ok(sep.kind)
}

/// Toggle the separation type between `Soft` and `Hard` for `(left_id, right_id)`.
///
/// # Errors
/// Returns an error message if the separation does not exist or cannot be converted to `Soft`.
pub fn toggle_separation_kind(
    source: &mut AudioSourceData,
    left_id: NoteBlobId,
    right_id: NoteBlobId,
) -> Result<SeparationKind, &'static str> {
    let current = source
        .separations
        .iter()
        .find(|s| s.left_blob_id == left_id && s.right_blob_id == right_id)
        .map(|s| s.kind)
        .ok_or("separation not found")?;
    let next = match current {
        SeparationKind::Soft => SeparationKind::Hard,
        SeparationKind::Hard => SeparationKind::Soft,
    };
    set_separation_kind(source, left_id, right_id, next)
}

/// Find the following note blob ID eligible to merge with `blob_id` via "Merge Notes".
#[must_use]
pub fn find_following_blob_id(source: &AudioSourceData, blob_id: NoteBlobId) -> Option<NoteBlobId> {
    if let Some(sep) = source
        .separations
        .iter()
        .find(|s| s.left_blob_id == blob_id)
    {
        return Some(sep.right_blob_id);
    }
    // For monophonic/percussive sources, also allow merging with the immediately following
    // chronological note across a brief unvoiced gap.
    if source.algorithm == AlgorithmMode::PolyphonicDna {
        return None;
    }
    let cur = source.detected_blobs.iter().find(|b| b.id == blob_id)?;
    let cur_end = cur.logical_end_sample();
    let max_gap = (source.sample_rate * 2.0) as usize;
    source
        .detected_blobs
        .iter()
        .filter(|b| {
            b.id != blob_id
                && b.start_sample >= cur.start_sample
                && b.logical_start_sample() >= cur.logical_start_sample()
                && b.logical_start_sample().saturating_sub(cur_end) <= max_gap
        })
        .min_by_key(|b| (b.logical_start_sample(), b.id))
        .map(|b| b.id)
}

/// Automatically choose the best musical interior split sample inside `blob` for the
/// "Separate Note" command.
#[must_use]
pub fn find_auto_split_sample(source: &AudioSourceData, blob: &NoteBlob) -> Option<usize> {
    let (min_s, max_s) = valid_split_sample_bounds(blob);
    if min_s >= max_s {
        return None;
    }

    if let Some(track) = blob.harmonic_track.as_ref() {
        let n = track.frames.len();
        if n < MIN_HARMONIC_FRAMES * 2 {
            return None;
        }
        let hop = track.hop_size.max(1);
        let logical_start = blob.start_sample + track.window_size / 2;

        // Evaluate interior frames [margin .. n - margin] combining pitch inflection slope,
        // RMS amplitude valley depth, and mild center balance.
        let margin = (n as f32 * 0.15).ceil() as usize;
        let lo = margin.clamp(MIN_HARMONIC_FRAMES, n / 2);
        let hi = (n.saturating_sub(margin)).clamp(lo, n - MIN_HARMONIC_FRAMES);

        let mut rms_vals = Vec::with_capacity(n);
        let mut midi_vals = Vec::with_capacity(n);
        let mut max_rms = 1e-6_f32;
        for (i, fr) in track.frames.iter().enumerate() {
            let r = fr.amplitudes.iter().map(|&a| a * a).sum::<f32>().sqrt();
            max_rms = max_rms.max(r);
            rms_vals.push(r);
            let m = if fr.f0_hz > 20.0 {
                hz_to_midi(fr.f0_hz)
            } else {
                blob.pitch_contour
                    .get(i)
                    .copied()
                    .unwrap_or(blob.detected_midi)
            };
            midi_vals.push(m);
        }

        let mut best_k = n / 2;
        let mut best_score = f32::NEG_INFINITY;
        let mid_f = n as f32 * 0.5;
        let span_f = (n as f32 * 0.5).max(1.0);

        for k in lo..=hi {
            let prev = k.saturating_sub(1);
            let next = (k + 1).min(n - 1);
            let pitch_slope = (midi_vals[next] - midi_vals[prev]).abs();
            // Difference between left-window mean and right-window mean pitch.
            let win = 3usize.min(k).min(n - k);
            let left_mean: f32 = midi_vals[k - win..k].iter().sum::<f32>() / win.max(1) as f32;
            let right_mean: f32 = midi_vals[k..k + win].iter().sum::<f32>() / win.max(1) as f32;
            let pitch_step = (right_mean - left_mean).abs();

            let norm_rms = rms_vals[k] / max_rms;
            let valley_score = (1.0 - norm_rms).clamp(0.0, 1.0);
            let center_bias = 1.0 - ((k as f32 - mid_f).abs() / span_f).clamp(0.0, 1.0);

            let score =
                2.0 * pitch_step + 1.2 * pitch_slope + 0.65 * valley_score + 0.15 * center_bias;
            if score > best_score {
                best_score = score;
                best_k = k;
            }
        }

        return Some((logical_start + best_k * hop).clamp(min_s, max_s));
    }

    // Percussive or non-harmonic blob: look for the strongest interior energy rise or midpoint.
    let total = source.num_samples();
    let start = blob.start_sample.min(total);
    let end = (blob.start_sample + blob.duration_samples).min(total);
    if end > start + MIN_PERCUSSIVE_SAMPLES * 2 && !source.channels.is_empty() {
        let mono = mix_to_mono(&source.channels);
        let step = 128usize;
        let margin = ((end - start) as f32 * 0.18) as usize;
        let lo = (start + margin).max(min_s);
        let hi = (end.saturating_sub(margin)).min(max_s);
        if hi > lo + step {
            let mut best_pos = usize::midpoint(start, end);
            let mut best_flux = 0.0_f32;
            let mut pos = lo;
            while pos + step <= hi {
                let before = compute_rms(&mono[pos.saturating_sub(step)..pos]);
                let after = compute_rms(&mono[pos..(pos + step).min(end)]);
                let flux = (after - before).max(0.0);
                if flux > best_flux {
                    best_flux = flux;
                    best_pos = pos;
                }
                pos += step;
            }
            if best_flux > 0.02 {
                return Some(best_pos.clamp(min_s, max_s));
            }
        }
    }

    Some(usize::midpoint(min_s, max_s))
}

/// Detect rising/falling slope split samples inside a melodic vibrato/trill note for the
/// "Separate Notes as Trills" command.
///
/// Turns each pronounced "hill" (local pitch maximum) and "valley" (local pitch minimum)
/// into its own note blob by placing separations on the slopes between consecutive extrema.
/// Returns an empty `Vec` if the pitch fluctuations are not pronounced enough.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn find_trill_split_samples(blob: &NoteBlob) -> Vec<usize> {
    if blob.kind != BlobKind::Melodic {
        return Vec::new();
    }
    let contour = &blob.pitch_contour;
    let n = contour.len();
    if n < TRILL_MIN_EXTREMUM_GAP_FRAMES * 2 + 2 {
        return Vec::new();
    }

    // Light 3-tap smoothing to ignore 1-frame YIN jitter while preserving vibrato hills & valleys.
    let mut smooth = Vec::with_capacity(n);
    for i in 0..n {
        let prev = contour[i.saturating_sub(1)];
        let cur = contour[i];
        let next = contour[(i + 1).min(n - 1)];
        smooth.push(0.25 * prev + 0.5 * cur + 0.25 * next);
    }

    // Check overall pitch swing first: fluctuations must be fairly pronounced.
    let min_p = smooth.iter().copied().fold(f32::INFINITY, f32::min);
    let max_p = smooth.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if !min_p.is_finite() || !max_p.is_finite() || (max_p - min_p) < TRILL_MIN_SWING_SEMITONES {
        return Vec::new();
    }

    // State-machine peak/trough detector with hysteresis `TRILL_MIN_SWING_SEMITONES`.
    // Each extremum is `(frame_idx, is_hill, midi_val)`.
    let mut extrema: Vec<(usize, bool, f32)> = Vec::new();
    let mut seeking_hill: Option<bool> = None;
    let mut cand_max_i = 0usize;
    let mut cand_max_v = smooth[0];
    let mut cand_min_i = 0usize;
    let mut cand_min_v = smooth[0];

    for (i, &v) in smooth.iter().enumerate().skip(1) {
        match seeking_hill {
            None => {
                if v > cand_max_v {
                    cand_max_v = v;
                    cand_max_i = i;
                }
                if v < cand_min_v {
                    cand_min_v = v;
                    cand_min_i = i;
                }
                if cand_max_v - v >= TRILL_MIN_SWING_SEMITONES {
                    extrema.push((cand_max_i, true, cand_max_v));
                    cand_min_i = i;
                    cand_min_v = v;
                    seeking_hill = Some(false);
                } else if v - cand_min_v >= TRILL_MIN_SWING_SEMITONES {
                    extrema.push((cand_min_i, false, cand_min_v));
                    cand_max_i = i;
                    cand_max_v = v;
                    seeking_hill = Some(true);
                }
            }
            Some(true) => {
                if v >= cand_max_v {
                    cand_max_v = v;
                    cand_max_i = i;
                } else if cand_max_v - v >= TRILL_MIN_SWING_SEMITONES
                    && extrema.last().is_none_or(|&(last_i, _, _)| {
                        cand_max_i >= last_i + TRILL_MIN_EXTREMUM_GAP_FRAMES
                    })
                {
                    extrema.push((cand_max_i, true, cand_max_v));
                    cand_min_i = i;
                    cand_min_v = v;
                    seeking_hill = Some(false);
                }
            }
            Some(false) => {
                if v <= cand_min_v {
                    cand_min_v = v;
                    cand_min_i = i;
                } else if v - cand_min_v >= TRILL_MIN_SWING_SEMITONES
                    && extrema.last().is_none_or(|&(last_i, _, _)| {
                        cand_min_i >= last_i + TRILL_MIN_EXTREMUM_GAP_FRAMES
                    })
                {
                    extrema.push((cand_min_i, false, cand_min_v));
                    cand_max_i = i;
                    cand_max_v = v;
                    seeking_hill = Some(true);
                }
            }
        }
    }

    // Flush trailing extremum if it differs significantly from the last confirmed extremum.
    if let Some(&(_, last_is_hill, last_v)) = extrema.last() {
        if last_is_hill && last_v - cand_min_v >= TRILL_MIN_SWING_SEMITONES * 0.7 {
            extrema.push((cand_min_i, false, cand_min_v));
        } else if !last_is_hill && cand_max_v - last_v >= TRILL_MIN_SWING_SEMITONES * 0.7 {
            extrema.push((cand_max_i, true, cand_max_v));
        }
    }

    if extrema.len() < 2 {
        return Vec::new();
    }

    // Place a note separation on the rising/falling slope between every consecutive hill & valley.
    let (min_s, max_s) = valid_split_sample_bounds(blob);
    if min_s >= max_s {
        return Vec::new();
    }

    let logical_start = blob.logical_start_sample();
    let logical_span = blob.logical_end_sample().saturating_sub(logical_start);
    let mut split_frames: Vec<usize> = Vec::new();

    for pair in extrema.windows(2) {
        let (i0, _, v0) = pair[0];
        let (i1, _, v1) = pair[1];
        if i1 <= i0 + 1 {
            continue;
        }
        let mid_pitch = f32::midpoint(v0, v1);
        let mut best_i = usize::midpoint(i0, i1);
        let mut best_dist = f32::INFINITY;
        for (idx, &val) in smooth.iter().enumerate().take(i1).skip(i0 + 1) {
            let d = (val - mid_pitch).abs();
            if d < best_dist {
                best_dist = d;
                best_i = idx;
            }
        }
        if best_i >= MIN_HARMONIC_FRAMES
            && best_i + MIN_HARMONIC_FRAMES <= n
            && split_frames
                .last()
                .is_none_or(|&prev| best_i >= prev + MIN_HARMONIC_FRAMES)
        {
            split_frames.push(best_i);
        }
    }

    split_frames
        .into_iter()
        .filter_map(|k| {
            let sample = if let Some(track) = blob.harmonic_track.as_ref() {
                let frame_k = if track.frames.len() == n {
                    k
                } else {
                    ((k as f64 / n as f64) * track.frames.len() as f64).round() as usize
                };
                logical_start + frame_k * track.hop_size.max(1)
            } else {
                logical_start + ((k as f64 / n as f64) * logical_span as f64).round() as usize
            };
            if sample >= min_s && sample <= max_s {
                Some(sample)
            } else {
                None
            }
        })
        .collect()
}

/// Apply "Separate Notes as Trills" to a single blob (splitting sequentially from left to right).
/// Returns the IDs of all resulting note blobs (empty if no splits were made).
pub fn separate_blob_as_trills(
    source: &mut AudioSourceData,
    modifications: &mut BTreeMap<AudioModificationId, AudioModificationData>,
    blob_id: NoteBlobId,
) -> Vec<NoteBlobId> {
    if source.algorithm != AlgorithmMode::Melodic {
        return Vec::new();
    }
    let Some(blob) = source
        .detected_blobs
        .iter()
        .find(|b| b.id == blob_id)
        .cloned()
    else {
        return Vec::new();
    };
    let split_samples = find_trill_split_samples(&blob);
    if split_samples.is_empty() {
        return Vec::new();
    }

    let mut result_ids = vec![blob_id];
    let mut current_id = blob_id;
    for split_sample in split_samples {
        if let Some((_left, right)) =
            split_blob_at_sample(source, modifications, current_id, split_sample)
        {
            result_ids.push(right);
            current_id = right;
        }
    }
    if result_ids.len() <= 1 {
        Vec::new()
    } else {
        result_ids
    }
}

/// Apply "Separate Note" (automatic split point) to a list of blobs.
pub fn auto_separate_blobs(
    source: &mut AudioSourceData,
    modifications: &mut BTreeMap<AudioModificationId, AudioModificationData>,
    blob_ids: &[NoteBlobId],
) -> Vec<(NoteBlobId, NoteBlobId)> {
    let mut created = Vec::new();
    for &bid in blob_ids {
        let Some(blob) = source.detected_blobs.iter().find(|b| b.id == bid).cloned() else {
            continue;
        };
        if let Some(split_sample) = find_auto_split_sample(source, &blob)
            && let Some(pair) = split_blob_at_sample(source, modifications, bid, split_sample)
        {
            created.push(pair);
        }
    }
    created
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{AnalysisConfig, analyze_audio_source_full, apply_analysis_result};
    use crate::dsp::{MAX_HARMONICS, midi_to_hz};

    fn make_two_pitch_harmonic_source(sr: f64, f0_a: f32, f0_b: f32) -> AudioSourceData {
        let half_len = (sr * 0.25) as usize;
        let total = half_len * 2;
        let mut samples = vec![0.0_f32; total];
        for (i, slot) in samples.iter_mut().enumerate() {
            let t = i as f32 / sr as f32;
            let hz = if i < half_len { f0_a } else { f0_b };
            *slot = 0.45 * (std::f32::consts::TAU * hz * t).sin();
        }
        let mut src = AudioSourceData::new(1, "two_pitch".into(), sr, vec![samples.clone()]);

        // Build a single synthetic blob spanning both halves so we can test fission & pitch center recalc!
        let hop = 256usize;
        let win = 2048usize;
        let num_frames = (total - win) / hop + 1;
        let mut frames = Vec::with_capacity(num_frames);
        let mut contour = Vec::with_capacity(num_frames);
        for f in 0..num_frames {
            let center = f * hop + win / 2;
            let hz = if center < half_len { f0_a } else { f0_b };
            let midi = hz_to_midi(hz);
            contour.push(midi);
            let mut amps = [0.0_f32; MAX_HARMONICS];
            amps[0] = 0.45;
            frames.push(HarmonicFrame {
                f0_hz: hz,
                voiced_weight: 1.0,
                pan: 0.0,
                amplitudes: amps,
                phases: [0.0; MAX_HARMONICS],
                envelope: [0.45; crate::dsp::ENVELOPE_BINS],
            });
        }
        let orig_harm = vec![samples];
        let track = Arc::new(HarmonicTrack {
            hop_size: hop,
            window_size: win,
            sample_rate: sr as f32,
            frames,
            orig_harmonic_channels: orig_harm,
        });
        let blob = NoteBlob {
            id: 1,
            source_id: 1,
            start_sample: 0,
            duration_samples: total,
            detected_midi: 63.5,
            pitch_offset_semitones: 0.0,
            fine_cents: 0.0,
            formant_shift_semitones: 0.0,
            time_offset_samples: 0,
            end_offset_samples: 0,
            gain_db: 0.0,
            muted: false,
            rms_level: 0.6,
            sibilance_ratio: 0.0,
            kind: BlobKind::Melodic,
            pitch_contour: contour,
            harmonic_track: Some(track),
        };
        src.detected_blobs = vec![blob];
        src.next_blob_id = 2;
        src.algorithm = AlgorithmMode::Melodic;
        src
    }

    #[test]
    fn split_recalculates_pitch_centers_and_partitions_harmonics_bit_transparently() {
        let sr = 48_000.0;
        let mut src = make_two_pitch_harmonic_source(sr, midi_to_hz(60.0), midi_to_hz(67.0));
        let orig_harm = src.detected_blobs[0]
            .harmonic_track
            .as_ref()
            .unwrap()
            .orig_harmonic_channels[0]
            .clone();
        let mut mods = BTreeMap::new();

        let split_sample = (sr * 0.25) as usize;
        let (left_id, right_id) =
            split_blob_at_sample(&mut src, &mut mods, 1, split_sample).expect("split");

        assert_eq!(src.detected_blobs.len(), 2);
        let left = src.detected_blobs.iter().find(|b| b.id == left_id).unwrap();
        let right = src
            .detected_blobs
            .iter()
            .find(|b| b.id == right_id)
            .unwrap();
        assert!(
            (left.detected_midi - 60.0).abs() < 0.15,
            "left pitch center should move to C4 (60.0), got {}",
            left.detected_midi
        );
        assert!(
            (right.detected_midi - 67.0).abs() < 0.15,
            "right pitch center should move to G4 (67.0), got {}",
            right.detected_midi
        );

        // Soft separation created with can_be_soft = true.
        assert_eq!(src.separations.len(), 1);
        assert_eq!(src.separations[0].kind, SeparationKind::Soft);
        assert!(src.separations[0].can_be_soft);

        // Verify bit-transparent harmonic partition: left + right == original.
        let mut sum = vec![0.0_f32; orig_harm.len()];
        let lh = &left.harmonic_track.as_ref().unwrap().orig_harmonic_channels[0];
        let rh = &right
            .harmonic_track
            .as_ref()
            .unwrap()
            .orig_harmonic_channels[0];
        for (i, &v) in lh.iter().enumerate() {
            sum[left.start_sample + i] += v;
        }
        for (i, &v) in rh.iter().enumerate() {
            sum[right.start_sample + i] += v;
        }
        let max_err = orig_harm
            .iter()
            .zip(sum.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_err < 1e-5,
            "expected bit-transparent COLA split, max_err={max_err}"
        );

        // Move separation right and back, then merge -> exact original harmonic audio recovered!
        assert!(move_separation(
            &mut src,
            &mut mods,
            left_id,
            right_id,
            (sr * 0.32) as usize
        ));
        assert!(move_separation(
            &mut src,
            &mut mods,
            left_id,
            right_id,
            (sr * 0.18) as usize
        ));
        let merged_id = merge_blobs(&mut src, &mut mods, left_id, right_id).expect("merge");
        assert_eq!(merged_id, left_id);
        assert_eq!(src.detected_blobs.len(), 1);
        assert_eq!(src.separations.len(), 0);

        let merged_harm = &src.detected_blobs[0]
            .harmonic_track
            .as_ref()
            .unwrap()
            .orig_harmonic_channels[0];
        let rt_err = orig_harm
            .iter()
            .zip(merged_harm.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            rt_err < 1e-5,
            "expected lossless split->move->merge round-trip, err={rt_err}"
        );
    }

    #[test]
    fn hard_and_soft_conversion_rules_match_spec() {
        let sr = 48_000.0;
        let mut src = make_two_pitch_harmonic_source(sr, midi_to_hz(60.0), midi_to_hz(64.0));
        let mut mods = BTreeMap::new();
        let (l, r) = split_blob_at_sample(&mut src, &mut mods, 1, (sr * 0.25) as usize).unwrap();

        // Soft -> Hard always succeeds; Hard (originally soft) -> Soft succeeds.
        assert_eq!(
            toggle_separation_kind(&mut src, l, r),
            Ok(SeparationKind::Hard)
        );
        assert_eq!(
            toggle_separation_kind(&mut src, l, r),
            Ok(SeparationKind::Soft)
        );

        // Original hard separation (can_be_soft = false) cannot become soft.
        src.separations[0].kind = SeparationKind::Hard;
        src.separations[0].can_be_soft = false;
        assert!(toggle_separation_kind(&mut src, l, r).is_err());

        // Percussive mode: initial separations are Hard, and CAN be converted to Soft.
        let len = (sr * 0.8) as usize;
        let mut perc = vec![0.0_f32; len];
        let mut seed = 0x1234_5678_u32;
        for &ht in &[0.1_f64, 0.45] {
            let start = (ht * sr) as usize;
            for j in 0..3600 {
                if start + j >= len {
                    break;
                }
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let n = ((seed >> 9) as f32 / (1u32 << 23) as f32) * 2.0 - 1.0;
                let t = j as f32 / sr as f32;
                perc[start + j] += 0.6 * n * (-t * 45.0).exp();
            }
        }
        let mut perc_src = AudioSourceData::new(2, "perc".into(), sr, vec![perc]);
        let res = analyze_audio_source_full(
            &perc_src,
            AnalysisConfig::for_algorithm(AlgorithmMode::Percussive),
            |_| {},
        );
        apply_analysis_result(&mut perc_src, AlgorithmMode::Percussive, res);
        assert_ne!(perc_src.separations.len(), 0);
        let sep = perc_src.separations[0];
        assert_eq!(sep.kind, SeparationKind::Hard);
        assert!(sep.can_be_soft);
        assert_eq!(
            toggle_separation_kind(&mut perc_src, sep.left_blob_id, sep.right_blob_id),
            Ok(SeparationKind::Soft)
        );
    }

    #[test]
    fn separate_notes_as_trills_slices_vibrato_hills_and_valleys_only_in_melodic_mode() {
        let sr = 48_000.0;
        let hop = 256usize;
        let win = 2048usize;
        let num_frames = 120usize;
        let total = num_frames * hop + win;
        let mut frames = Vec::with_capacity(num_frames);
        let mut contour = Vec::with_capacity(num_frames);

        // 3 full vibrato cycles with ±1.0 semitone swing (pronounced trill).
        for f in 0..num_frames {
            let phase = (f as f32 / num_frames as f32) * 3.0 * std::f32::consts::TAU;
            let midi = 69.0 + 1.0 * phase.sin();
            contour.push(midi);
            let mut amps = [0.0_f32; MAX_HARMONICS];
            amps[0] = 0.5;
            frames.push(HarmonicFrame {
                f0_hz: midi_to_hz(midi),
                voiced_weight: 1.0,
                pan: 0.0,
                amplitudes: amps,
                phases: [0.0; MAX_HARMONICS],
                envelope: [0.5; crate::dsp::ENVELOPE_BINS],
            });
        }

        let mut src = AudioSourceData::new(3, "trill".into(), sr, vec![vec![0.0; total]]);
        src.algorithm = AlgorithmMode::Melodic;
        src.detected_blobs = vec![NoteBlob {
            id: 1,
            source_id: 3,
            start_sample: 0,
            duration_samples: total,
            detected_midi: 69.0,
            pitch_offset_semitones: 0.0,
            fine_cents: 0.0,
            formant_shift_semitones: 0.0,
            time_offset_samples: 0,
            end_offset_samples: 0,
            gain_db: 0.0,
            muted: false,
            rms_level: 0.7,
            sibilance_ratio: 0.0,
            kind: BlobKind::Melodic,
            pitch_contour: contour,
            harmonic_track: Some(Arc::new(HarmonicTrack {
                hop_size: hop,
                window_size: win,
                sample_rate: sr as f32,
                frames,
                orig_harmonic_channels: vec![vec![0.0; total]],
            })),
        }];
        src.next_blob_id = 2;

        // Rejected in non-Melodic algorithm modes.
        let mut mods = BTreeMap::new();
        src.algorithm = AlgorithmMode::PolyphonicDna;
        assert_eq!(separate_blob_as_trills(&mut src, &mut mods, 1).len(), 0);

        // Succeeds in Melodic mode and alternates hill/valley pitch centers.
        src.algorithm = AlgorithmMode::Melodic;
        let created = separate_blob_as_trills(&mut src, &mut mods, 1);
        assert!(
            created.len() >= 5,
            "expected >= 5 hill/valley notes from 3-cycle trill, got {}",
            created.len()
        );
        let midis: Vec<f32> = src.detected_blobs.iter().map(|b| b.detected_midi).collect();
        let has_hill = midis.iter().any(|&m| m > 69.4);
        let has_valley = midis.iter().any(|&m| m < 68.6);
        assert!(
            has_hill && has_valley,
            "expected alternating hills (>69.4) and valleys (<68.6), got {midis:?}"
        );
    }

    #[test]
    fn flat_note_is_untouched_by_trill_separation_but_split_by_auto_separate() {
        let sr = 48_000.0;
        let mut src = make_two_pitch_harmonic_source(sr, midi_to_hz(69.0), midi_to_hz(69.0));
        let mut mods = BTreeMap::new();

        // Flat note has no trill fluctuations -> no-op.
        assert_eq!(separate_blob_as_trills(&mut src, &mut mods, 1).len(), 0);

        // Auto Separate Note still splits the note cleanly near center.
        let auto = auto_separate_blobs(&mut src, &mut mods, &[1]);
        assert_eq!(auto.len(), 1);
        assert_eq!(src.detected_blobs.len(), 2);
    }

    #[test]
    fn overlapping_multi_note_split_cuts_all_selected_notes_at_same_timestamp() {
        let sr = 48_000.0;
        let mut src = make_two_pitch_harmonic_source(sr, midi_to_hz(60.0), midi_to_hz(60.0));
        src.algorithm = AlgorithmMode::PolyphonicDna;
        let mut b2 = src.detected_blobs[0].clone();
        b2.id = 2;
        b2.detected_midi = 64.0;
        b2.kind = BlobKind::Polyphonic;
        let mut b3 = src.detected_blobs[0].clone();
        b3.id = 3;
        b3.detected_midi = 67.0;
        b3.kind = BlobKind::Polyphonic;
        src.detected_blobs[0].kind = BlobKind::Polyphonic;
        src.detected_blobs.push(b2);
        src.detected_blobs.push(b3);
        src.next_blob_id = 4;

        let mut mods = BTreeMap::new();
        let split_sample = (sr * 0.25) as usize;
        let pairs = split_blobs_at_sample(&mut src, &mut mods, &[1, 2, 3], split_sample);
        assert_eq!(pairs.len(), 3);
        assert_eq!(src.detected_blobs.len(), 6);
        assert_eq!(src.separations.len(), 3);
    }
}

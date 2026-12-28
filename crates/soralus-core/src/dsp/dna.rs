//! Direct Note Access (DNA) polyphonic multi-F0 extraction, shared-overtone energy
//! partitioning, and per-note harmonic track isolation.

use crate::analysis::{AnalysisConfig, AnalysisResult};
use crate::dsp::fft::{Complex32, Radix2Fft, hann_window, parabolic_peak_log};
use crate::dsp::pitch::{PitchFrameSample, compute_musical_pitch_center};
use crate::dsp::spectral::{
    SpectralFrame, analyze_zero_phase_frame, build_spectral_envelope, classify_frame_voicing,
    collect_sibilance_spans, synthesize_exact_harmonic_blob,
};
use crate::dsp::{
    MAX_HARMONICS, MAX_POLYPHONY, eval_envelope, hz_to_midi, midi_to_hz, mix_to_mono,
};
use crate::model::{AudioSourceData, BlobKind, HarmonicFrame, HarmonicTrack, NoteBlob};
use std::sync::Arc;

const DNA_FFT_SIZE: usize = 4096;
const DNA_HOP_SIZE: usize = 512;

struct ActiveVoice {
    start_frame: usize,
    last_frame: usize,
    last_midi: f32,
    pitches: Vec<PitchFrameSample>,
    f0s: Vec<f32>,
    harmonic_frames: Vec<HarmonicFrame>,
    per_ch_partials: Vec<Vec<[Complex32; MAX_HARMONICS]>>,
    sibilance_sum: f32,
    rms_peak: f32,
}

/// Analyze a polyphonic [`AudioSourceData`] with Direct Note Access (DNA), separating
/// overlapping harmonic series and shared overtones into independent [`NoteBlob`]s
/// plus an exact unpitched/noise residual.
#[allow(clippy::too_many_lines)]
pub fn analyze_polyphonic_dna(
    source: &AudioSourceData,
    config: AnalysisConfig,
    mut on_progress: impl FnMut(f32),
) -> AnalysisResult {
    let total_samples = source.num_samples();
    let num_channels = source.num_channels();
    if total_samples < DNA_FFT_SIZE || num_channels == 0 {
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
    let fft = Radix2Fft::new(DNA_FFT_SIZE);
    let window = hann_window(DNA_FFT_SIZE);
    let win_sum: f32 = window.iter().sum();
    let num_frames = (total_samples - DNA_FFT_SIZE) / DNA_HOP_SIZE + 1;
    let max_voices = config.max_polyphony.clamp(1, MAX_POLYPHONY);

    // Restrict DNA multi-F0 search to the selected vocal input type's frequency bounds.
    let min_midi = hz_to_midi(config.min_hz).clamp(36.0, 84.0);
    let max_midi = hz_to_midi(config.max_hz).clamp(min_midi + 1.0, 88.0);
    let min_frames = ((f64::from(config.min_note_ms) / 1000.0) * source.sample_rate
        / DNA_HOP_SIZE as f64)
        .ceil()
        .max(2.0) as usize;

    let mut scratch = vec![Complex32::ZERO; DNA_FFT_SIZE];
    let mut voicings = Vec::with_capacity(num_frames);
    let mut active_voices: Vec<ActiveVoice> = Vec::new();
    let mut finished_voices: Vec<ActiveVoice> = Vec::new();

    for frame_idx in 0..num_frames {
        let start = frame_idx * DNA_HOP_SIZE;
        let mono_win = &mono[start..start + DNA_FFT_SIZE];
        let mono_spec = analyze_zero_phase_frame(mono_win, &window, win_sum, &fft, &mut scratch);
        let voicing = classify_frame_voicing(
            mono_win,
            &mono_spec.mags,
            sr,
            DNA_FFT_SIZE,
            config.sibilance_threshold,
        );
        voicings.push(voicing);

        let mut ch_specs: Vec<SpectralFrame> = Vec::with_capacity(num_channels);
        if voicing.rms >= config.silence_rms && !voicing.is_sibilant {
            for ch in source.channels.iter() {
                let ch_win = &ch[start..start + DNA_FFT_SIZE];
                ch_specs.push(analyze_zero_phase_frame(
                    ch_win,
                    &window,
                    win_sum,
                    &fft,
                    &mut scratch,
                ));
            }

            let detected_f0s = detect_multi_f0_frame(
                &mono_spec.mags,
                sr,
                DNA_FFT_SIZE,
                min_midi,
                max_midi,
                config.silence_rms,
                max_voices,
            );

            if !detected_f0s.is_empty() {
                let ch_refs: Vec<&SpectralFrame> = ch_specs.iter().collect();
                let voiced_w = ((config.sibilance_threshold - voicing.sibilance_score)
                    / (config.sibilance_threshold - 0.22).max(0.05))
                .clamp(0.0, 1.0);
                let partitioned = partition_shared_overtones(
                    &mono_spec,
                    &ch_refs,
                    &detected_f0s,
                    voiced_w,
                    sr,
                    DNA_FFT_SIZE,
                );

                // Match frame detections to active polyphonic voice tracks by nearest pitch.
                let mut voice_matched = vec![false; active_voices.len()];
                let mut det_matched = vec![false; detected_f0s.len()];

                // Build candidate pairs sorted by pitch distance.
                let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
                for (d_idx, &f0) in detected_f0s.iter().enumerate() {
                    let midi = hz_to_midi(f0);
                    for (v_idx, v) in active_voices.iter().enumerate() {
                        let dist = (midi - v.last_midi).abs();
                        if dist <= config.note_split_semitones {
                            pairs.push((dist, v_idx, d_idx));
                        }
                    }
                }
                pairs.sort_by(|a, b| a.0.total_cmp(&b.0));

                for (_dist, v_idx, d_idx) in pairs {
                    if voice_matched[v_idx] || det_matched[d_idx] {
                        continue;
                    }
                    voice_matched[v_idx] = true;
                    det_matched[d_idx] = true;
                    let f0 = detected_f0s[d_idx];
                    let midi = hz_to_midi(f0);
                    let (hframe, ch_parts) = partitioned[d_idx].clone();
                    let voice = &mut active_voices[v_idx];
                    // Fill any 1-frame dropout gap with a silent bridge frame.
                    while voice.start_frame + voice.f0s.len() < frame_idx {
                        voice.f0s.push(0.0);
                        voice.harmonic_frames.push(HarmonicFrame::default());
                        voice
                            .per_ch_partials
                            .push(vec![[Complex32::ZERO; MAX_HARMONICS]; num_channels]);
                    }
                    voice.last_frame = frame_idx;
                    voice.last_midi = midi;
                    voice.pitches.push(PitchFrameSample {
                        midi,
                        rms: voicing.rms,
                        harmonicity: voicing.harmonicity.max(0.4),
                    });
                    voice.f0s.push(f0);
                    voice.harmonic_frames.push(hframe);
                    voice.per_ch_partials.push(ch_parts);
                    voice.sibilance_sum += voicing.sibilance_score;
                    voice.rms_peak = voice.rms_peak.max(voicing.rms);
                }

                // Spawn new voice tracks for unmatched detections.
                for (d_idx, &f0) in detected_f0s.iter().enumerate() {
                    if det_matched[d_idx] {
                        continue;
                    }
                    let midi = hz_to_midi(f0);
                    let (hframe, ch_parts) = partitioned[d_idx].clone();
                    active_voices.push(ActiveVoice {
                        start_frame: frame_idx,
                        last_frame: frame_idx,
                        last_midi: midi,
                        pitches: vec![PitchFrameSample {
                            midi,
                            rms: voicing.rms,
                            harmonicity: voicing.harmonicity.max(0.4),
                        }],
                        f0s: vec![f0],
                        harmonic_frames: vec![hframe],
                        per_ch_partials: vec![ch_parts],
                        sibilance_sum: voicing.sibilance_score,
                        rms_peak: voicing.rms,
                    });
                }
            }
        }

        // Flush voices that have been inactive for >= 2 frames.
        let mut remaining = Vec::with_capacity(active_voices.len());
        for voice in active_voices.drain(..) {
            if frame_idx.saturating_sub(voice.last_frame) >= 2 {
                finished_voices.push(voice);
            } else {
                remaining.push(voice);
            }
        }
        active_voices = remaining;

        if frame_idx % 16 == 0 || frame_idx + 1 == num_frames {
            on_progress(((frame_idx + 1) as f32 / num_frames.max(1) as f32).clamp(0.0, 1.0));
        }
    }
    finished_voices.extend(active_voices);

    // Sort voices chronologically then by pitch for deterministic ID assignment.
    finished_voices.sort_by(|a, b| {
        a.start_frame
            .cmp(&b.start_frame)
            .then_with(|| a.last_midi.total_cmp(&b.last_midi))
    });

    let mut total_harmonics = vec![vec![0.0_f32; total_samples]; num_channels];
    let mut blobs = Vec::new();
    let mut next_id = 1_u64;

    for voice in finished_voices {
        if voice.pitches.len() < min_frames {
            continue;
        }
        let detected_midi = compute_musical_pitch_center(&voice.pitches);
        let start_sample = voice.start_frame * DNA_HOP_SIZE;
        let raw_dur = voice.f0s.len() * DNA_HOP_SIZE + DNA_FFT_SIZE;
        let duration_samples = raw_dur
            .min(total_samples.saturating_sub(start_sample))
            .max(DNA_HOP_SIZE);

        let orig_harmonic_channels = synthesize_exact_harmonic_blob(
            &voice.f0s,
            &voice.per_ch_partials,
            num_channels,
            duration_samples,
            DNA_FFT_SIZE,
            DNA_HOP_SIZE,
            sr,
        );

        for (tot_ch, blob_ch) in total_harmonics
            .iter_mut()
            .zip(orig_harmonic_channels.iter())
        {
            for (i, &s) in blob_ch.iter().enumerate() {
                let dst = start_sample + i;
                if dst < total_samples {
                    tot_ch[dst] += s;
                }
            }
        }

        let avg_sib = (voice.sibilance_sum / voice.pitches.len().max(1) as f32).clamp(0.0, 1.0);
        let track = Arc::new(HarmonicTrack {
            hop_size: DNA_HOP_SIZE,
            window_size: DNA_FFT_SIZE,
            sample_rate: sr,
            frames: voice.harmonic_frames,
            orig_harmonic_channels,
        });

        blobs.push(NoteBlob {
            id: next_id,
            source_id: source.id,
            start_sample,
            duration_samples,
            detected_midi,
            pitch_offset_semitones: 0.0,
            fine_cents: 0.0,
            formant_shift_semitones: 0.0,
            time_offset_samples: 0,
            end_offset_samples: 0,
            gain_db: 0.0,
            muted: false,
            rms_level: (voice.rms_peak * 2.5).clamp(0.18, 1.0),
            sibilance_ratio: avg_sib,
            kind: BlobKind::Polyphonic,
            pitch_contour: voice.pitches.iter().map(|p| p.midi).collect(),
            harmonic_track: Some(track),
        });
        next_id += 1;
    }

    // Exact residual: r[ch](t) = orig[ch](t) - sum_n h_n[ch](t).
    let mut residual = vec![vec![0.0_f32; total_samples]; num_channels];
    for ch in 0..num_channels {
        let src_ch = &source.channels[ch];
        let harm_ch = &total_harmonics[ch];
        let res_ch = &mut residual[ch];
        for i in 0..total_samples {
            res_ch[i] = src_ch[i] - harm_ch[i];
        }
    }

    let sibilance_regions = collect_sibilance_spans(&voicings, DNA_HOP_SIZE, config.silence_rms);

    AnalysisResult {
        blobs,
        separations: Vec::new(),
        residual,
        sibilance_regions,
    }
}

/// Iterative multi-F0 harmonic salience extractor operating on a single STFT magnitude frame.
#[allow(clippy::too_many_lines)]
fn detect_multi_f0_frame(
    mags: &[f32],
    sample_rate: f32,
    fft_size: usize,
    min_midi: f32,
    max_midi: f32,
    silence_rms: f32,
    max_voices: usize,
) -> Vec<f32> {
    let bin_hz = sample_rate / fft_size as f32;
    let max_bin = mags.len().saturating_sub(1);
    let peak_mag = mags.iter().copied().fold(0.0_f32, f32::max);
    if peak_mag < silence_rms * 0.25 {
        return Vec::new();
    }

    let mut work_mag = mags.to_vec();
    let mut detected: Vec<f32> = Vec::with_capacity(max_voices);
    let mut initial_score = 0.0_f32;
    let nyquist_cap = (sample_rate * 0.42).min(8000.0);

    let step_midi = 0.25_f32;
    let steps = ((max_midi - min_midi) / step_midi).ceil() as usize;

    for iter in 0..max_voices {
        let mut best_score = 0.0_f32;
        let mut best_f0 = 0.0_f32;

        for s in 0..=steps {
            let cand_midi = min_midi + s as f32 * step_midi;
            let f0 = midi_to_hz(cand_midi);
            if f0 < 40.0 || f0 * 2.0 >= nyquist_cap {
                continue;
            }
            // Skip candidates too close to an already-detected F0.
            if detected
                .iter()
                .any(|&prev| (hz_to_midi(prev) - cand_midi).abs() < 0.75)
            {
                continue;
            }

            let fund_bin = (f0 / bin_hz).round() as usize;
            if fund_bin < 2 || fund_bin + 2 >= max_bin {
                continue;
            }
            // Fundamental must be a genuine local spectral peak (rejects mainlobe skirts of neighbors!).
            let Some(fund_mag) = local_true_peak_mag(&work_mag, fund_bin, 1) else {
                continue;
            };
            if fund_mag < peak_mag * 0.10 {
                continue;
            }

            let mut score = 0.0_f32;
            let mut odd_sum = 0.0_f32;
            let mut even_sum = 0.0_f32;
            let mut active_harmonics = 0usize;
            for h in 1..=8usize {
                let h_hz = f0 * h as f32;
                if h_hz >= nyquist_cap {
                    break;
                }
                let b = (h_hz / bin_hz).round() as usize;
                if b + 1 >= max_bin {
                    break;
                }
                let radius = if h <= 3 { 1 } else { 2 };
                let h_mag = local_true_peak_mag(&work_mag, b, radius).unwrap_or(0.0);
                let weight = 1.0 / (h as f32).powf(0.65);
                score += h_mag * weight;
                if h % 2 == 1 {
                    odd_sum += h_mag;
                } else {
                    even_sum += h_mag;
                }
                if h_mag > peak_mag * 0.03 {
                    active_harmonics += 1;
                }
            }

            if active_harmonics == 0 {
                continue;
            }
            if active_harmonics == 1 {
                score *= 0.65;
            }

            // Reject phantom subharmonics (e.g. f0/2) whose odd harmonics are weak vs even harmonics.
            if even_sum > 1e-6 && odd_sum < even_sum * 0.55 {
                score *= 0.25;
            }

            if score > best_score {
                best_score = score;
                best_f0 = f0;
            }
        }

        if best_score <= 0.0 || best_f0 <= 0.0 {
            break;
        }
        if iter == 0 {
            initial_score = best_score;
        } else if best_score < initial_score * 0.20 {
            break;
        }

        // Refine F0 using parabolic peak interpolation across its true local-max harmonics.
        let refined_f0 = refine_f0_from_harmonics(&work_mag, best_f0, bin_hz, nyquist_cap);
        detected.push(refined_f0);

        // Suppress this voice's harmonic peaks cleanly without eroding nearby notes.
        for h in 1..=16usize {
            let h_hz = refined_f0 * h as f32;
            if h_hz >= sample_rate * 0.45 {
                break;
            }
            let center = (h_hz / bin_hz).round() as usize;
            let lo = center.saturating_sub(2);
            let hi = (center + 2).min(max_bin);
            for (b, slot) in work_mag.iter_mut().enumerate().take(hi + 1).skip(lo) {
                let dist = b.abs_diff(center);
                let atten = match dist {
                    0 => 0.02,
                    1 => 0.15,
                    _ => 0.55,
                };
                *slot *= atten;
            }
        }
    }

    detected.sort_by(f32::total_cmp);
    detected
}

/// Return the strongest true local maximum (`mags[b] >= mags[b-1] && mags[b] >= mags[b+1]`)
/// within `center ± radius`, rejecting sloped mainlobe skirts of neighboring notes.
fn local_true_peak_mag(mags: &[f32], center: usize, radius: usize) -> Option<f32> {
    let last = mags.len().saturating_sub(2);
    let lo = center.saturating_sub(radius).max(1);
    let hi = (center + radius).min(last);
    let mut best: Option<f32> = None;
    for b in lo..=hi {
        let m = mags[b];
        if m >= mags[b - 1] && m >= mags[b + 1] {
            best = Some(best.map_or(m, |prev| prev.max(m)));
        }
    }
    best
}

fn refine_f0_from_harmonics(mags: &[f32], approx_f0: f32, bin_hz: f32, nyquist_cap: f32) -> f32 {
    let max_bin = mags.len().saturating_sub(1);
    let mut weighted_f0 = 0.0_f32;
    let mut weight_sum = 0.0_f32;
    for h in 1..=6usize {
        let target_hz = approx_f0 * h as f32;
        if target_hz >= nyquist_cap {
            break;
        }
        let nominal = (target_hz / bin_hz).round() as usize;
        let lo = nominal.saturating_sub(2).max(1);
        let hi = (nominal + 2).min(max_bin);
        let mut best_bin = nominal.clamp(1, max_bin);
        let mut best_mag = mags[best_bin];
        for (b, &m) in mags.iter().enumerate().take(hi + 1).skip(lo) {
            if m > best_mag {
                best_mag = m;
                best_bin = b;
            }
        }
        if best_mag > 1e-6 {
            let (refined_bin, refined_amp) = parabolic_peak_log(mags, best_bin);
            let est_f0 = (refined_bin * bin_hz) / h as f32;
            if (est_f0 / approx_f0 - 1.0).abs() < 0.04 {
                let w = refined_amp * refined_amp;
                weighted_f0 += est_f0 * w;
                weight_sum += w;
            }
        }
    }
    if weight_sum > 1e-12 {
        weighted_f0 / weight_sum
    } else {
        approx_f0
    }
}

/// Partition observed harmonic partials across simultaneous DNA voices, using each voice's
/// uncontested spectral envelope to disambiguate colliding overtones cleanly.
#[allow(clippy::too_many_lines)]
fn partition_shared_overtones(
    mono_spec: &SpectralFrame,
    channel_specs: &[&SpectralFrame],
    f0s: &[f32],
    voiced_weight: f32,
    sample_rate: f32,
    fft_size: usize,
) -> Vec<(HarmonicFrame, Vec<[Complex32; MAX_HARMONICS]>)> {
    let num_voices = f0s.len();
    let num_ch = channel_specs.len().max(1);
    let bin_hz = sample_rate / fft_size as f32;
    let nyquist_limit = sample_rate * 0.45;
    let max_bin = mono_spec.mags.len().saturating_sub(1);

    // Step 1: Locate raw observed bin & amplitude for each (voice, harmonic).
    let mut raw_bins = vec![[0usize; MAX_HARMONICS]; num_voices];
    let mut raw_amps = vec![[0.0_f32; MAX_HARMONICS]; num_voices];
    let mut raw_phases = vec![[0.0_f32; MAX_HARMONICS]; num_voices];
    let mut contested = vec![[false; MAX_HARMONICS]; num_voices];

    for (v, &f0) in f0s.iter().enumerate() {
        for h in 0..MAX_HARMONICS {
            let hz = f0 * (h + 1) as f32;
            if hz >= nyquist_limit {
                break;
            }
            let nominal = (hz / bin_hz).round() as usize;
            let radius = ((hz * 0.02) / bin_hz).clamp(1.0, 3.0).ceil() as usize;
            let lo = nominal.saturating_sub(radius).max(1);
            let hi = (nominal + radius).min(max_bin);
            let mut best_b = nominal.clamp(1, max_bin);
            let mut best_m = mono_spec.mags[best_b];
            for (b, &m) in mono_spec.mags.iter().enumerate().take(hi + 1).skip(lo) {
                if m > best_m {
                    best_m = m;
                    best_b = b;
                }
            }
            let (_rb, refined_amp) = parabolic_peak_log(&mono_spec.mags, best_b);
            raw_bins[v][h] = best_b;
            raw_amps[v][h] = refined_amp;
            raw_phases[v][h] = mono_spec.bins[best_b].arg();
        }
    }

    // Step 2: Detect colliding overtones across distinct simultaneous voices.
    for (v, voice_contested) in contested.iter_mut().enumerate() {
        for (h, flag) in voice_contested.iter_mut().enumerate() {
            let f_vh = f0s[v] * (h + 1) as f32;
            if f_vh >= nyquist_limit {
                break;
            }
            let tol = (0.028 * f_vh).max(24.0);
            for (u, &f0_u) in f0s.iter().enumerate() {
                if u == v {
                    continue;
                }
                let nearest_k = (f_vh / f0_u).round().max(1.0);
                if nearest_k as usize <= MAX_HARMONICS && (nearest_k * f0_u - f_vh).abs() < tol {
                    *flag = true;
                    break;
                }
            }
        }
    }

    // Step 3: Build smooth prior envelope per voice from its UNCONTESTED harmonics.
    let mut prior_envelopes = Vec::with_capacity(num_voices);
    for v in 0..num_voices {
        let mut knots = Vec::with_capacity(MAX_HARMONICS);
        for h in 0..MAX_HARMONICS {
            let hz = f0s[v] * (h + 1) as f32;
            if hz >= nyquist_limit {
                break;
            }
            if !contested[v][h] && raw_amps[v][h] > 1e-6 {
                knots.push((hz, raw_amps[v][h]));
            }
        }
        // Fallback if almost all harmonics collided: anchor on fundamental with 1/k^0.85 tilt.
        if knots.len() < 2 {
            let a1 = raw_amps[v][0].max(1e-5);
            for h in 0..8usize {
                let hz = f0s[v] * (h + 1) as f32;
                if hz < nyquist_limit {
                    knots.push((hz, a1 / ((h + 1) as f32).powf(0.85)));
                }
            }
        }
        prior_envelopes.push(build_spectral_envelope(&knots));
    }

    // Step 4: Partition contested overtones proportionally to each voice's prior envelope.
    let mut results = Vec::with_capacity(num_voices);
    for (v, &f0) in f0s.iter().enumerate() {
        let mut amplitudes = [0.0_f32; MAX_HARMONICS];
        let mut phases = [0.0_f32; MAX_HARMONICS];
        let mut per_ch_complex = vec![[Complex32::ZERO; MAX_HARMONICS]; num_ch];
        let mut left_e = 0.0_f32;
        let mut right_e = 0.0_f32;
        let mut final_knots = Vec::with_capacity(MAX_HARMONICS);

        for h in 0..MAX_HARMONICS {
            let hz = f0 * (h + 1) as f32;
            if hz >= nyquist_limit || raw_bins[v][h] == 0 {
                break;
            }
            let share = if contested[v][h] {
                let tol = (0.028 * hz).max(24.0);
                let my_env = eval_envelope(&prior_envelopes[v], hz);
                let mut sum_env = my_env;
                for (u, &f0_u) in f0s.iter().enumerate() {
                    if u == v {
                        continue;
                    }
                    let nearest_k = (hz / f0_u).round().max(1.0);
                    if nearest_k as usize <= MAX_HARMONICS && (nearest_k * f0_u - hz).abs() < tol {
                        sum_env += eval_envelope(&prior_envelopes[u], hz);
                    }
                }
                (my_env / sum_env.max(1e-12)).clamp(0.0, 1.0)
            } else {
                1.0
            };

            let amp = raw_amps[v][h] * share * voiced_weight;
            amplitudes[h] = amp;
            phases[h] = raw_phases[v][h];
            if amp > 1e-6 {
                final_knots.push((hz, amp));
            }

            let b = raw_bins[v][h];
            for (ch_idx, ch_spec) in channel_specs.iter().enumerate() {
                let (_cb, ch_amp) = parabolic_peak_log(&ch_spec.mags, b);
                let ch_phase = ch_spec.bins[b].arg();
                let parted = ch_amp * share * voiced_weight;
                per_ch_complex[ch_idx][h] = Complex32::from_polar(parted, ch_phase);
                if ch_idx == 0 {
                    left_e += parted * parted;
                } else if ch_idx == 1 {
                    right_e += parted * parted;
                }
            }
        }

        let pan = if channel_specs.len() >= 2 && (left_e + right_e) > 1e-12 {
            let l = left_e.sqrt();
            let r = right_e.sqrt();
            ((r - l) / (r + l)).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let envelope = build_spectral_envelope(&final_knots);
        results.push((
            HarmonicFrame {
                f0_hz: f0,
                voiced_weight,
                pan,
                amplitudes,
                phases,
                envelope,
            },
            per_ch_complex,
        ));
    }

    results
}

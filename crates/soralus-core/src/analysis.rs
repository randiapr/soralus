use crate::dsp::dna::analyze_polyphonic_dna;
use crate::dsp::fft::{Complex32, Radix2Fft, hann_window};
use crate::dsp::percussive::analyze_percussive;
use crate::dsp::pitch::{
    PitchFrameSample, compute_musical_pitch_center, valid_midi_from_hz, yin_pitch_hz,
};
use crate::dsp::spectral::{
    SpectralFrame, analyze_zero_phase_frame, classify_frame_voicing, collect_sibilance_spans,
    extract_harmonic_frame, synthesize_exact_harmonic_blob,
};
use crate::dsp::{MAX_HARMONICS, MAX_POLYPHONY, midi_to_hz, mix_to_mono};
use crate::model::{
    AlgorithmMode, AnalysisStatus, AudioSourceData, BlobKind, HarmonicFrame, HarmonicTrack,
    NoteBlob, NoteSeparation, SeparationKind, SibilanceSpan, VocalInputType,
};
use std::sync::Arc;

/// Configuration parameters for Soralus's Melodic, Percussive, and Polyphonic DNA analyzers.
#[derive(Clone, Copy, Debug)]
pub struct AnalysisConfig {
    /// Active analysis & resynthesis algorithm (`Melodic`, `Percussive`, or `PolyphonicDna`).
    pub algorithm: AlgorithmMode,
    /// Analysis window length in samples for melodic mode (power of two recommended).
    pub window_size: usize,
    /// Hop size between consecutive analysis frames in samples.
    pub hop_size: usize,
    /// Minimum detectable pitch in Hz.
    pub min_hz: f32,
    /// Maximum detectable pitch in Hz.
    pub max_hz: f32,
    /// YIN cumulative mean normalized difference threshold (`0.10..=0.25`).
    pub yin_threshold: f32,
    /// Minimum RMS amplitude for a frame to be considered voiced/active.
    pub silence_rms: f32,
    /// Minimum pitch jump (in semitones) that splits adjacent melodic notes.
    pub note_split_semitones: f32,
    /// Minimum note duration in milliseconds to discard transient glitches.
    pub min_note_ms: f32,
    /// Sibilance score threshold (`0.0..=1.0`) above which a frame is classified as unpitched consonant/breath.
    pub sibilance_threshold: f32,
    /// Maximum simultaneous voices extracted per frame in `PolyphonicDna` mode.
    pub max_polyphony: usize,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self {
            algorithm: AlgorithmMode::Melodic,
            window_size: 2048,
            hop_size: 256,
            // Tuned to human vocal tessitura (deep bass D#2 ~75 Hz to soprano D6 ~1150 Hz).
            min_hz: 75.0,
            max_hz: 1150.0,
            yin_threshold: 0.16,
            silence_rms: 0.008,
            note_split_semitones: 0.75,
            min_note_ms: 45.0,
            sibilance_threshold: 0.56,
            max_polyphony: MAX_POLYPHONY,
        }
    }
}

impl AnalysisConfig {
    /// Convenience constructor selecting a specific [`AlgorithmMode`] with studio defaults.
    #[must_use]
    pub fn for_algorithm(algorithm: AlgorithmMode) -> Self {
        Self::for_vocal(algorithm, VocalInputType::default())
    }

    /// Constructor tuning the pitch detector to both [`AlgorithmMode`] and [`VocalInputType`].
    #[must_use]
    pub fn for_vocal(algorithm: AlgorithmMode, input_type: VocalInputType) -> Self {
        let (min_hz, max_hz) = input_type.frequency_range_hz();
        Self {
            algorithm,
            min_hz,
            max_hz,
            ..Self::default()
        }
    }
}

/// Complete output of Soralus's spectral deconstruction pass.
#[derive(Clone, Debug)]
pub struct AnalysisResult {
    /// Detected editable note blobs (with attached harmonic & formant models when pitched).
    pub blobs: Vec<NoteBlob>,
    /// Initial note separation boundaries between consecutive detected blobs.
    pub separations: Vec<NoteSeparation>,
    /// Exact unpitched / sibilant / noise residual per channel (`orig - sum_n orig_harmonics`).
    pub residual: Vec<Vec<f32>>,
    /// Detected sibilance/unpitched spans for UI visualization & diagnostics.
    pub sibilance_regions: Vec<SibilanceSpan>,
}

/// Apply an [`AnalysisResult`] onto an [`AudioSourceData`] in place.
pub fn apply_analysis_result(
    source: &mut AudioSourceData,
    algorithm: AlgorithmMode,
    result: AnalysisResult,
) {
    source.algorithm = algorithm;
    source.next_blob_id = result.blobs.iter().map(|b| b.id).max().unwrap_or(0) + 1;
    source.detected_blobs = result.blobs;
    source.separations = result.separations;
    source.residual = Arc::new(result.residual);
    source.sibilance_regions = result.sibilance_regions;
    source.analysis_status = AnalysisStatus::Ready;
}

/// Full spectral deconstruction of an [`AudioSourceData`] according to `config.algorithm`.
/// Calls `on_progress` with values in `0.0..=1.0`.
pub fn analyze_audio_source_full(
    source: &AudioSourceData,
    config: AnalysisConfig,
    on_progress: impl FnMut(f32),
) -> AnalysisResult {
    match config.algorithm {
        AlgorithmMode::Melodic => analyze_melodic(source, config, on_progress),
        AlgorithmMode::Percussive => analyze_percussive(source, config, on_progress),
        AlgorithmMode::PolyphonicDna => analyze_polyphonic_dna(source, config, on_progress),
    }
}

/// Backward-compatible wrapper returning only the detected [`NoteBlob`]s.
pub fn analyze_audio_source(
    source: &AudioSourceData,
    config: AnalysisConfig,
    on_progress: impl FnMut(f32),
) -> Vec<NoteBlob> {
    analyze_audio_source_full(source, config, on_progress).blobs
}

/// Melodic analyzer: YIN F0 + spectral sibilance separation + harmonic overtone & formant
/// modeling + perceptually weighted musical pitch center + exact residual subtraction.
#[allow(clippy::too_many_lines)]
fn analyze_melodic(
    source: &AudioSourceData,
    config: AnalysisConfig,
    mut on_progress: impl FnMut(f32),
) -> AnalysisResult {
    let total_samples = source.num_samples();
    let num_channels = source.num_channels();
    let win_size = config.window_size.next_power_of_two().max(512);
    let hop_size = config.hop_size.max(64);
    if total_samples < win_size || num_channels == 0 {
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
    let min_tau = ((sr / config.max_hz).floor() as usize).max(2);
    let max_tau = ((sr / config.min_hz).ceil() as usize).min(win_size / 2);
    if min_tau >= max_tau {
        on_progress(1.0);
        return AnalysisResult {
            blobs: Vec::new(),
            separations: Vec::new(),
            residual: source.channels.as_ref().clone(),
            sibilance_regions: Vec::new(),
        };
    }

    let fft = Radix2Fft::new(win_size);
    let window = hann_window(win_size);
    let win_sum: f32 = window.iter().sum();
    let num_frames = (total_samples - win_size) / hop_size + 1;

    let mut diff = vec![0.0_f32; max_tau + 1];
    let mut cmnd = vec![0.0_f32; max_tau + 1];
    let mut scratch = vec![Complex32::ZERO; win_size];

    let mut frame_pitch: Vec<Option<PitchFrameSample>> = Vec::with_capacity(num_frames);
    let mut voicings = Vec::with_capacity(num_frames);
    let mut mono_specs: Vec<Option<SpectralFrame>> = Vec::with_capacity(num_frames);

    for frame_idx in 0..num_frames {
        let start = frame_idx * hop_size;
        let win_slice = &mono[start..start + win_size];
        let spec = analyze_zero_phase_frame(win_slice, &window, win_sum, &fft, &mut scratch);
        let voicing = classify_frame_voicing(
            win_slice,
            &spec.mags,
            sr,
            win_size,
            config.sibilance_threshold,
        );
        voicings.push(voicing);

        if voicing.rms < config.silence_rms || voicing.is_sibilant {
            frame_pitch.push(None);
            mono_specs.push(None);
        } else if let Some(hz) = yin_pitch_hz(
            win_slice,
            sr,
            min_tau,
            max_tau,
            config.yin_threshold,
            &mut diff,
            &mut cmnd,
        ) && (config.min_hz..=config.max_hz).contains(&hz)
            && has_fundamental_spectral_support(&spec.mags, hz, sr, win_size)
            && let Some(midi) = valid_midi_from_hz(hz)
        {
            frame_pitch.push(Some(PitchFrameSample {
                midi,
                rms: voicing.rms,
                harmonicity: voicing.harmonicity,
            }));
            mono_specs.push(Some(spec));
        } else {
            frame_pitch.push(None);
            mono_specs.push(None);
        }

        if frame_idx % 32 == 0 || frame_idx + 1 == num_frames {
            let p = ((frame_idx + 1) as f32 / num_frames.max(1) as f32).clamp(0.0, 1.0);
            on_progress(p * 0.55);
        }
    }

    let min_frames = ((f64::from(config.min_note_ms) / 1000.0) * source.sample_rate
        / hop_size as f64)
        .ceil()
        .max(2.0) as usize;

    // Segment contiguous pitched frames into raw melodic segments (start_frame..=end_frame).
    let segments = segment_melodic_frames(&frame_pitch, config.note_split_semitones, min_frames);

    let mut total_harmonics = vec![vec![0.0_f32; total_samples]; num_channels];
    let num_segments = segments.len().max(1);
    let mut blobs = Vec::with_capacity(segments.len());
    let mut separations = Vec::new();
    let mut prev_emitted: Option<(u64, usize)> = None;

    for (seg_idx, (start_frame, end_frame)) in segments.into_iter().enumerate() {
        let frame_count = end_frame - start_frame + 1;
        let mut pitch_samples = Vec::with_capacity(frame_count);
        let mut contour = Vec::with_capacity(frame_count);
        let mut f0s = Vec::with_capacity(frame_count);
        let mut harmonic_frames = Vec::with_capacity(frame_count);
        let mut per_ch_partials = Vec::with_capacity(frame_count);
        let mut rms_peak = 0.0_f32;
        let mut sib_sum = 0.0_f32;

        for f_idx in start_frame..=end_frame {
            let voicing = voicings[f_idx];
            sib_sum += voicing.sibilance_score;
            rms_peak = rms_peak.max(voicing.rms);

            if let (Some(ps), Some(mono_spec)) = (frame_pitch[f_idx], mono_specs[f_idx].as_ref()) {
                pitch_samples.push(ps);
                contour.push(ps.midi);
                let f0_hz = midi_to_hz(ps.midi);
                f0s.push(f0_hz);

                // Compute per-channel zero-phase spectra on voiced frames for exact stereo subtraction.
                let start = f_idx * hop_size;
                let mut ch_specs = Vec::with_capacity(num_channels);
                if num_channels == 1 {
                    ch_specs.push(mono_spec.clone());
                } else {
                    for ch in source.channels.iter() {
                        let ch_win = &ch[start..start + win_size];
                        ch_specs.push(analyze_zero_phase_frame(
                            ch_win,
                            &window,
                            win_sum,
                            &fft,
                            &mut scratch,
                        ));
                    }
                }
                let ch_refs: Vec<&SpectralFrame> = ch_specs.iter().collect();
                let voiced_w = ((config.sibilance_threshold - voicing.sibilance_score)
                    / (config.sibilance_threshold - 0.22).max(0.05))
                .clamp(0.0, 1.0);
                let (hframe, ch_parts) =
                    extract_harmonic_frame(mono_spec, &ch_refs, f0_hz, voiced_w, sr, win_size);
                harmonic_frames.push(hframe);
                per_ch_partials.push(ch_parts);
            } else {
                // 1-frame bridged dropout inside a note: zero harmonic weight so residual carries it.
                let prev_midi = contour.last().copied().unwrap_or(69.0);
                contour.push(prev_midi);
                f0s.push(0.0);
                harmonic_frames.push(HarmonicFrame::default());
                per_ch_partials.push(vec![[Complex32::ZERO; MAX_HARMONICS]; num_channels]);
            }
        }

        if pitch_samples.len() < min_frames {
            continue;
        }

        let detected_midi = compute_musical_pitch_center(&pitch_samples);
        let start_sample = start_frame * hop_size;
        // Full COLA Hann support so onset & offset taper smoothly to 0 and adjacent blobs partition unity.
        let raw_dur = frame_count * hop_size + win_size;
        let duration_samples = raw_dur
            .min(total_samples.saturating_sub(start_sample))
            .max(hop_size);

        let orig_harmonic_channels = synthesize_exact_harmonic_blob(
            &f0s,
            &per_ch_partials,
            num_channels,
            duration_samples,
            win_size,
            hop_size,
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

        let avg_sib = (sib_sum / frame_count.max(1) as f32).clamp(0.0, 1.0);
        let track = Arc::new(HarmonicTrack {
            hop_size,
            window_size: win_size,
            sample_rate: sr,
            frames: harmonic_frames,
            orig_harmonic_channels,
        });

        let blob_id = (seg_idx + 1) as u64;
        if let Some((prev_id, prev_end_frame)) = prev_emitted
            && start_frame <= prev_end_frame + 1
        {
            separations.push(NoteSeparation {
                left_blob_id: prev_id,
                right_blob_id: blob_id,
                kind: SeparationKind::Soft,
                can_be_soft: true,
            });
        }
        prev_emitted = Some((blob_id, end_frame));

        blobs.push(NoteBlob {
            id: blob_id,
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
            rms_level: (rms_peak * 2.5).clamp(0.15, 1.0),
            sibilance_ratio: avg_sib,
            kind: BlobKind::Melodic,
            pitch_contour: contour,
            harmonic_track: Some(track),
        });

        let seg_frac = (seg_idx + 1) as f32 / num_segments as f32;
        on_progress((0.55 + seg_frac * 0.43).clamp(0.0, 0.98));
    }

    on_progress(1.0);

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

    let sibilance_regions = collect_sibilance_spans(&voicings, hop_size, config.silence_rms);

    AnalysisResult {
        blobs,
        separations,
        residual,
        sibilance_regions,
    }
}

fn has_fundamental_spectral_support(
    mags: &[f32],
    f0_hz: f32,
    sample_rate: f32,
    fft_size: usize,
) -> bool {
    let peak = mags.iter().copied().fold(0.0_f32, f32::max);
    if peak <= 1e-7 {
        return false;
    }
    let bin_hz = sample_rate / fft_size as f32;
    let center = (f0_hz / bin_hz).round() as usize;
    let lo = center.saturating_sub(2).max(1);
    let hi = (center + 2).min(mags.len().saturating_sub(1));
    let fund_mag = mags[lo..=hi].iter().copied().fold(0.0_f32, f32::max);
    fund_mag >= peak * 0.08
}

fn segment_melodic_frames(
    frames: &[Option<PitchFrameSample>],
    split_semitones: f32,
    min_frames: usize,
) -> Vec<(usize, usize)> {
    let mut segments = Vec::new();
    let mut seg_start: Option<usize> = None;
    let mut seg_last_voiced: usize = 0;
    let mut seg_pitches: Vec<f32> = Vec::new();
    let mut unvoiced_gap: usize = 0;

    let flush = |segments: &mut Vec<(usize, usize)>, start: usize, end: usize, pitches: &[f32]| {
        if pitches.len() >= min_frames && end >= start {
            segments.push((start, end));
        }
    };

    for (idx, frame) in frames.iter().enumerate() {
        match *frame {
            Some(ps) => {
                if let Some(start) = seg_start {
                    let running_ref = seg_pitches[seg_pitches.len() / 2];
                    let pitch_jumped = (ps.midi - running_ref).abs() > split_semitones;
                    if pitch_jumped {
                        flush(&mut segments, start, seg_last_voiced, &seg_pitches);
                        seg_start = Some(idx);
                        seg_last_voiced = idx;
                        seg_pitches.clear();
                        seg_pitches.push(ps.midi);
                    } else {
                        seg_last_voiced = idx;
                        seg_pitches.push(ps.midi);
                    }
                    unvoiced_gap = 0;
                } else {
                    seg_start = Some(idx);
                    seg_last_voiced = idx;
                    seg_pitches.clear();
                    seg_pitches.push(ps.midi);
                    unvoiced_gap = 0;
                }
            }
            None => {
                if let Some(start) = seg_start {
                    unvoiced_gap += 1;
                    if unvoiced_gap >= 2 {
                        flush(&mut segments, start, seg_last_voiced, &seg_pitches);
                        seg_start = None;
                        seg_pitches.clear();
                        unvoiced_gap = 0;
                    }
                }
            }
        }
    }

    if let Some(start) = seg_start {
        flush(&mut segments, start, seg_last_voiced, &seg_pitches);
    }
    segments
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
        assert!(blobs[0].harmonic_track.is_some());
    }

    #[test]
    fn segments_multi_note_melody_into_distinct_blobs() {
        let sr = 48_000.0;
        let mut melody = Vec::new();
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

    #[test]
    fn dna_detects_simultaneous_vocal_harmony_with_shared_overtones() {
        let sr = 48_000.0;
        let len = (sr * 0.6) as usize;
        // 3-part vocal harmony: Baritone C3 (130.81 Hz, MIDI 48), Tenor G3 (196.00 Hz, MIDI 55),
        // Alto E4 (329.63 Hz, MIDI 64) — colliding on C3's 3rd harmonic & G3's 2nd harmonic (~392 Hz).
        let harmony_hz = [130.81_f32, 196.00, 329.63];
        let mut samples = vec![0.0_f32; len];
        for (i, slot) in samples.iter_mut().enumerate() {
            let t = i as f32 / sr as f32;
            let env = (i as f32 / 800.0).min(1.0) * ((len - i) as f32 / 800.0).min(1.0);
            let mut sum = 0.0_f32;
            for &f0 in &harmony_hz {
                for h in 1..=6usize {
                    let amp = 0.22 / (h as f32).powf(0.9);
                    sum += amp * (TAU * f0 * h as f32 * t).sin();
                }
            }
            *slot = sum * env;
        }

        let source = AudioSourceData::new(10, "VocalHarmony".into(), sr, vec![samples]);
        let res = analyze_audio_source_full(
            &source,
            AnalysisConfig::for_algorithm(AlgorithmMode::PolyphonicDna),
            |_| {},
        );

        let midis: Vec<f32> = res.blobs.iter().map(|b| b.detected_midi).collect();
        for expected in [48.0_f32, 55.0, 64.0] {
            assert!(
                midis.iter().any(|&m| (m - expected).abs() < 0.45),
                "expected DNA vocal harmony note near MIDI {expected}, got {midis:?}"
            );
        }
        assert!(res.blobs.iter().all(|b| b.kind == BlobKind::Polyphonic));
        assert!(res.blobs.iter().all(|b| b.harmonic_track.is_some()));
    }

    #[test]
    fn percussive_mode_slices_four_rhythmic_vocal_syllables() {
        let sr = 48_000.0;
        let len = (sr * 1.2) as usize;
        let mut samples = vec![0.0_f32; len];
        let hit_times = [0.1_f64, 0.35, 0.65, 0.9];
        // Deterministic vocal consonant burst + chest-voice plosive at each rhythmic vocal onset.
        let mut seed = 0x1234_5678_u32;
        for &ht in &hit_times {
            let start = (ht * sr) as usize;
            let hit_len = (sr * 0.08) as usize;
            for j in 0..hit_len {
                if start + j >= len {
                    break;
                }
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = ((seed >> 9) as f32 / (1u32 << 23) as f32) * 2.0 - 1.0;
                let t = j as f32 / sr as f32;
                let decay = (-t * 48.0).exp();
                let plosive = (TAU * 130.0 * t).sin() * (-t * 25.0).exp();
                samples[start + j] += (0.45 * noise + 0.45 * plosive) * decay;
            }
        }

        let source = AudioSourceData::new(11, "VocalRhythm".into(), sr, vec![samples]);
        let res = analyze_audio_source_full(
            &source,
            AnalysisConfig::for_algorithm(AlgorithmMode::Percussive),
            |_| {},
        );

        assert_eq!(
            res.blobs.len(),
            4,
            "expected 4 percussive hit blobs, got {:?}",
            res.blobs
                .iter()
                .map(|b| b.start_sample as f64 / sr)
                .collect::<Vec<_>>()
        );
        for (blob, &expected_t) in res.blobs.iter().zip(hit_times.iter()) {
            let actual_t = blob.start_sample as f64 / sr;
            assert!(
                (actual_t - expected_t).abs() < 0.02,
                "expected hit near {expected_t}s, got {actual_t}s"
            );
            assert_eq!(blob.kind, BlobKind::Percussive);
        }
    }

    #[test]
    fn vocal_input_type_restricts_frequency_bounds_for_soprano_and_low_male() {
        let sr = 48_000.0;
        // 82.41 Hz (E2, deep bass vocal) — valid for LowMale, rejected by Soprano (165..1250 Hz).
        let low_voice = sine_wave(82.41, sr, 0.5);
        let src_low = AudioSourceData::new(20, "LowMale".into(), sr, vec![low_voice]);
        let low_male_blobs = analyze_audio_source(
            &src_low,
            AnalysisConfig::for_vocal(AlgorithmMode::Melodic, VocalInputType::LowMale),
            |_| {},
        );
        let soprano_blobs_on_low = analyze_audio_source(
            &src_low,
            AnalysisConfig::for_vocal(AlgorithmMode::Melodic, VocalInputType::Soprano),
            |_| {},
        );
        assert_eq!(low_male_blobs.len(), 1);
        assert!((low_male_blobs[0].detected_midi - 40.0).abs() < 0.25);
        assert_eq!(
            soprano_blobs_on_low.len(),
            0,
            "Soprano input type must reject low 82 Hz rumble"
        );

        // 784 Hz (G5, high soprano) — valid for Soprano, rejected by LowMale (65..520 Hz).
        let high_voice = sine_wave(784.0, sr, 0.5);
        let src_high = AudioSourceData::new(21, "Soprano".into(), sr, vec![high_voice]);
        let soprano_blobs = analyze_audio_source(
            &src_high,
            AnalysisConfig::for_vocal(AlgorithmMode::Melodic, VocalInputType::Soprano),
            |_| {},
        );
        let low_male_on_high = analyze_audio_source(
            &src_high,
            AnalysisConfig::for_vocal(AlgorithmMode::Melodic, VocalInputType::LowMale),
            |_| {},
        );
        assert_eq!(soprano_blobs.len(), 1);
        assert!((soprano_blobs[0].detected_midi - 79.0).abs() < 0.25);
        assert_eq!(
            low_male_on_high.len(),
            0,
            "LowMale input type must reject high 784 Hz overtone range"
        );
    }
}

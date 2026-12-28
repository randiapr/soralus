use crate::dsp::{ENVELOPE_BINS, MAX_HARMONICS, eval_envelope, hz_to_midi};
use crate::model::{
    AlgorithmMode, HarmonicTrack, PitchCorrectionSettings, RenderBlob, RenderPlan, RenderRegion,
    SoftTransition,
};
use crate::shared::AudioCommand;
use std::f32::consts::TAU;
use std::sync::Arc;

/// Size of each Hann-windowed overlap-add grain used for percussive body resampling fallback.
const GRAIN_SAMPLES: usize = 1024;
const HALF_GRAIN: usize = GRAIN_SAMPLES / 2;

/// Precomputed single-period cosine wavetable size for zero-trig RT additive synthesis.
const COS_TABLE_LEN: usize = 4096;

/// Pre-allocated simultaneous polyphonic harmonic voice slots in the RT audio thread.
const MAX_RT_VOICES: usize = 16;

/// Pre-allocated phase-continuous oscillator bank state for one active note blob.
#[derive(Clone, Copy)]
struct HarmonicVoiceState {
    in_use: bool,
    region_id: u64,
    blob_id: u64,
    last_timeline_sample: i64,
    /// Normalized `[0.0, 1.0)` phase accumulators for harmonics `k = 1..=MAX_HARMONICS`.
    phases: [f32; MAX_HARMONICS],
    /// Cached mono harmonic sum + stereo pan for the current `timeline_sample` so multi-channel
    /// frames only evaluate the oscillator bank once per sample frame.
    cached_sample_pos: i64,
    cached_mono: f32,
    cached_pan: f32,
    /// Exponentially smoothed real-time pitch correction (in semitones) driven by
    /// Retune Speed, Humanize, and Flex-Tune.
    smoothed_corr_st: f32,
}

impl Default for HarmonicVoiceState {
    fn default() -> Self {
        Self {
            in_use: false,
            region_id: 0,
            blob_id: 0,
            last_timeline_sample: i64::MIN,
            phases: [0.0; MAX_HARMONICS],
            cached_sample_pos: i64::MIN,
            cached_mono: 0.0,
            cached_pan: 0.0,
            smoothed_corr_st: 0.0,
        }
    }
}

/// Short preview voice triggered when clicking or dragging a note blob in the editor.
struct AuditionVoice {
    channels: Arc<Vec<Vec<f32>>>,
    residual: Arc<Vec<Vec<f32>>>,
    harmonic_track: Option<Arc<HarmonicTrack>>,
    algorithm: AlgorithmMode,
    start_sample: usize,
    duration_samples: usize,
    cursor: usize,
    pitch_ratio: f32,
    formant_ratio: f32,
    gain: f32,
    source_sample_rate: f64,
    phases: [f32; MAX_HARMONICS],
    phases_initialized: bool,
    cached_cursor: usize,
    cached_mono: f32,
    cached_pan: f32,
}

/// Real-time piano reference tone voice triggered when clicking the piano-roll keyboard.
#[derive(Clone, Copy)]
struct PianoKeyVoice {
    freq_hz: f32,
    phases: [f32; 4],
    elapsed_samples: usize,
    releasing: bool,
    release_gain: f32,
    cached_sample: f32,
}

/// Real-time lock-free audio renderer for Soralus (zero heap allocations in `render_sample`).
pub struct RenderEngine {
    plan: Arc<RenderPlan>,
    sample_rate: f64,
    /// Standalone transport state (used when DAW transport is absent / not playing).
    standalone_playing: bool,
    standalone_position_samples: i64,
    standalone_loop: bool,
    standalone_loop_start: i64,
    standalone_loop_end: i64,
    /// Active one-shot audition preview voice.
    audition: Option<AuditionVoice>,
    /// Active piano keyboard key preview voice.
    piano_key: Option<PianoKeyVoice>,
    /// Precomputed Hann window table (`GRAIN_SAMPLES`) so `process()` does zero trig.
    hann: [f32; GRAIN_SAMPLES],
    /// Precomputed 1-period cosine wavetable (`COS_TABLE_LEN`) for zero-trig harmonic synthesis.
    cos_table: [f32; COS_TABLE_LEN],
    /// Pre-allocated pool of RT harmonic voice states (zero heap allocations on audio thread).
    voice_pool: [HarmonicVoiceState; MAX_RT_VOICES],
    /// Next slot cursor for simple round-robin replacement when all voice slots are occupied.
    voice_evict_cursor: usize,
}

impl Default for RenderEngine {
    fn default() -> Self {
        Self::new(44_100.0)
    }
}

impl RenderEngine {
    #[must_use]
    pub fn new(sample_rate: f64) -> Self {
        let mut hann = [0.0_f32; GRAIN_SAMPLES];
        for (i, slot) in hann.iter_mut().enumerate() {
            *slot = 0.5 * (1.0 - (TAU * i as f32 / GRAIN_SAMPLES as f32).cos());
        }
        let mut cos_table = [0.0_f32; COS_TABLE_LEN];
        for (i, slot) in cos_table.iter_mut().enumerate() {
            *slot = (TAU * i as f32 / COS_TABLE_LEN as f32).cos();
        }
        Self {
            plan: Arc::new(RenderPlan::default()),
            sample_rate: if sample_rate > 0.0 {
                sample_rate
            } else {
                44_100.0
            },
            standalone_playing: false,
            standalone_position_samples: 0,
            standalone_loop: true,
            standalone_loop_start: 0,
            standalone_loop_end: 0,
            audition: None,
            piano_key: None,
            hann,
            cos_table,
            voice_pool: [HarmonicVoiceState::default(); MAX_RT_VOICES],
            voice_evict_cursor: 0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        if sample_rate > 0.0 {
            self.sample_rate = sample_rate;
        }
    }

    fn total_plan_samples(&self) -> i64 {
        (self.plan.total_duration_seconds * self.sample_rate)
            .round()
            .max(0.0) as i64
    }

    pub fn set_plan(&mut self, plan: Arc<RenderPlan>) {
        let prev_dur = self.plan.total_duration_seconds;
        let next_dur = plan.total_duration_seconds;
        self.plan = plan;
        // Reset custom loop range when switching to a different-length document/track
        // so seeking past a previously shorter track never wraps prematurely.
        if (next_dur - prev_dur).abs() > 1e-3 {
            self.standalone_loop_start = 0;
            self.standalone_loop_end = 0;
        }
        let total = self.total_plan_samples();
        if total > 0 {
            self.standalone_position_samples = self.standalone_position_samples.clamp(0, total);
        } else {
            self.standalone_position_samples = 0;
        }
    }

    pub fn apply_command(&mut self, cmd: AudioCommand) {
        match cmd {
            AudioCommand::StandalonePlay => {
                let total = self.total_plan_samples();
                if total > 0 && self.standalone_position_samples >= total {
                    self.standalone_position_samples = 0;
                }
                self.audition = None;
                self.standalone_playing = true;
                self.reset_voice_continuity();
            }
            AudioCommand::StandaloneStop => {
                self.standalone_playing = false;
                self.audition = None;
                self.reset_voice_continuity();
            }
            AudioCommand::StandaloneSeek(pos) => {
                let total = self.total_plan_samples();
                let clamped = if total > 0 {
                    pos.clamp(0, total)
                } else {
                    pos.max(0)
                };
                self.standalone_position_samples = clamped;
                if total > 0 && clamped >= total {
                    self.standalone_playing = false;
                }
                self.audition = None;
                self.reset_voice_continuity();
            }
            AudioCommand::StandaloneSetLoop {
                enabled,
                start_samples,
                end_samples,
            } => {
                self.standalone_loop = enabled;
                self.standalone_loop_start = start_samples.max(0);
                self.standalone_loop_end = end_samples.max(self.standalone_loop_start);
            }
            AudioCommand::AuditionBlob {
                channels,
                residual,
                harmonic_track,
                algorithm,
                source_sample_rate,
                start_sample,
                duration_samples,
                pitch_ratio,
                formant_ratio,
                gain,
            } => {
                let max_preview = (self.sample_rate * 0.55) as usize;
                self.audition = Some(AuditionVoice {
                    channels,
                    residual,
                    harmonic_track,
                    algorithm,
                    start_sample,
                    duration_samples: duration_samples.min(max_preview).max(256),
                    cursor: 0,
                    pitch_ratio: pitch_ratio.clamp(0.25, 4.0),
                    formant_ratio: formant_ratio.clamp(0.25, 4.0),
                    gain,
                    source_sample_rate,
                    phases: [0.0; MAX_HARMONICS],
                    phases_initialized: false,
                    cached_cursor: usize::MAX,
                    cached_mono: 0.0,
                    cached_pan: 0.0,
                });
            }
            AudioCommand::AuditionPianoKey { midi_note } => {
                let freq_hz = 440.0 * 2.0_f32.powf((f32::from(midi_note) - 69.0) / 12.0);
                self.piano_key = Some(PianoKeyVoice {
                    freq_hz,
                    phases: [0.0; 4],
                    elapsed_samples: 0,
                    releasing: false,
                    release_gain: 1.0,
                    cached_sample: 0.0,
                });
            }
            AudioCommand::StopPianoKey => {
                if let Some(voice) = &mut self.piano_key {
                    voice.releasing = true;
                }
            }
        }
    }

    fn reset_voice_continuity(&mut self) {
        for v in &mut self.voice_pool {
            v.in_use = false;
            v.last_timeline_sample = i64::MIN;
            v.cached_sample_pos = i64::MIN;
            v.smoothed_corr_st = 0.0;
        }
    }

    #[must_use]
    pub fn standalone_playing(&self) -> bool {
        self.standalone_playing
    }

    #[must_use]
    pub fn standalone_position_samples(&self) -> i64 {
        self.standalone_position_samples
    }

    /// Find or allocate a pre-allocated RT voice slot for `(region_id, blob_id)`.
    fn acquire_voice_slot(&mut self, region_id: u64, blob_id: u64, timeline_sample: i64) -> usize {
        for (idx, v) in self.voice_pool.iter().enumerate() {
            if v.in_use && v.region_id == region_id && v.blob_id == blob_id {
                return idx;
            }
        }
        // Prefer an unused or stale slot before evicting round-robin.
        for (idx, v) in self.voice_pool.iter().enumerate() {
            if !v.in_use || timeline_sample.abs_diff(v.last_timeline_sample) > 4 {
                self.voice_pool[idx] = HarmonicVoiceState {
                    in_use: true,
                    region_id,
                    blob_id,
                    ..HarmonicVoiceState::default()
                };
                return idx;
            }
        }
        let slot = self.voice_evict_cursor % MAX_RT_VOICES;
        self.voice_evict_cursor = self.voice_evict_cursor.wrapping_add(1);
        self.voice_pool[slot] = HarmonicVoiceState {
            in_use: true,
            region_id,
            blob_id,
            ..HarmonicVoiceState::default()
        };
        slot
    }

    /// Render a single frame (stereo/multi-channel) from the active regions at `timeline_sample`,
    /// returning `true` if any region contributed audio.
    fn sample_regions_at(
        &mut self,
        timeline_sample: i64,
        channel: usize,
        settings: PitchCorrectionSettings,
    ) -> (f32, bool) {
        let plan = Arc::clone(&self.plan);
        let mut out = 0.0_f32;
        let mut active = false;
        let timeline_sec = timeline_sample as f64 / self.sample_rate;

        for reg in &plan.regions {
            let r = &reg.region;
            if timeline_sec < r.start_in_playback_seconds
                || timeline_sec >= r.start_in_playback_seconds + r.duration_in_playback_seconds
            {
                continue;
            }
            if reg.channels.is_empty() {
                continue;
            }
            active = true;
            let rel_sec =
                (timeline_sec - r.start_in_playback_seconds) + r.start_in_modification_seconds;
            let src_pos = rel_sec * reg.source_sample_rate;
            out += self.sample_region_with_blobs(reg, channel, timeline_sample, src_pos, settings);
        }

        (out, active)
    }

    #[allow(clippy::too_many_lines)]
    fn sample_region_with_blobs(
        &mut self,
        reg: &RenderRegion,
        channel: usize,
        timeline_sample: i64,
        src_pos: f64,
        settings: PitchCorrectionSettings,
    ) -> f32 {
        let num_channels = reg.channels.len();
        if num_channels == 0 || src_pos < 0.0 {
            return 0.0;
        }
        let ch_idx = channel.min(num_channels - 1);
        let src_ch = &reg.channels[ch_idx];
        if src_ch.is_empty() {
            return 0.0;
        }
        let res_ch = reg
            .residual
            .get(ch_idx)
            .map_or(src_ch.as_slice(), Vec::as_slice);

        // Start with the exact unpitched/sibilant/noise residual (never pitch-shifted!).
        let mut out = lerp_sample(res_ch, src_pos);
        let pos_i = src_pos.floor() as i64;

        match reg.algorithm {
            AlgorithmMode::Melodic | AlgorithmMode::PolyphonicDna => {
                for blob in &reg.blobs {
                    let shifted_start = blob.start_sample as i64 + blob.time_offset_samples;
                    let shifted_end = (blob.start_sample as i64
                        + blob.duration_samples as i64
                        + blob.end_offset_samples)
                        .max(shifted_start + 256);
                    if pos_i < shifted_start || pos_i >= shifted_end {
                        continue;
                    }
                    let eff_dur = (shifted_end - shifted_start) as f64;
                    let orig_dur = blob.duration_samples.max(1) as f64;
                    let local_pos = (src_pos - shifted_start as f64) * (orig_dur / eff_dur);
                    let edge_fade = blob.harmonic_track.as_ref().map_or_else(
                        || boundary_fade(local_pos, orig_dur, 256.0),
                        |track| {
                            cola_blob_envelope(
                                local_pos,
                                track.frames.len(),
                                track.window_size,
                                track.hop_size,
                            )
                        },
                    );

                    if blob.muted {
                        // In monophonic Melodic mode, muting a note also gates its unshared residual bed.
                        // In Polyphonic DNA mode, keep the shared breath/room residual intact for simultaneous vocal lines.
                        if reg.algorithm == AlgorithmMode::Melodic {
                            out *= 1.0 - edge_fade;
                        }
                        continue;
                    }

                    let base_manual_shift_st =
                        blob.pitch_offset_semitones + blob.fine_cents / 100.0;
                    let half_win = blob
                        .harmonic_track
                        .as_ref()
                        .map_or(0.0, |t| t.window_size as f64 * 0.5);
                    let (eff_pitch_shift_st, eff_formant_st, eff_gain_linear) =
                        apply_soft_transitions(
                            local_pos,
                            orig_dur,
                            half_win,
                            blob.soft_prev,
                            blob.soft_next,
                            base_manual_shift_st,
                            blob.formant_shift_semitones,
                            blob.gain_linear,
                        );
                    let formant_ratio = 2.0_f32.powf(
                        (eff_formant_st + settings.formant_shift_semitones).clamp(-24.0, 24.0)
                            / 12.0,
                    );

                    let Some(track) = blob.harmonic_track.as_ref() else {
                        let center_correction = (blob.detected_midi.round() - blob.detected_midi)
                            * settings.pitch_center;
                        let pitch_ratio =
                            2.0_f32.powf((eff_pitch_shift_st + center_correction) / 12.0);
                        let s = read_pitch_shifted_with_hann(
                            &self.hann,
                            src_ch,
                            blob,
                            local_pos,
                            pitch_ratio,
                        );
                        out += s * eff_gain_linear * edge_fade;
                        continue;
                    };

                    // Whole-blob invariant: never switch between `orig_harmonic_channels` and the
                    // phase-continuous oscillator bank mid-note, or a phase jump click occurs at the
                    // transition boundary when an unedited note borders an edited soft-separated note.
                    let identity_harmonic = base_manual_shift_st.abs() < 1e-4
                        && settings.pitch_center.abs() < 1e-4
                        && (blob.formant_shift_semitones + settings.formant_shift_semitones).abs()
                            < 1e-4
                        && blob.time_offset_samples == 0
                        && blob.end_offset_samples == 0
                        && !blob_has_soft_neighbor_delta(
                            blob,
                            base_manual_shift_st,
                            blob.formant_shift_semitones,
                            blob.gain_linear,
                        );

                    if identity_harmonic && !track.orig_harmonic_channels.is_empty() {
                        // Bit-transparent exact reconstruction path: residual + orig_harmonic == orig.
                        let orig_h_ch = &track.orig_harmonic_channels
                            [ch_idx.min(track.orig_harmonic_channels.len() - 1)];
                        out += lerp_sample(orig_h_ch, local_pos) * blob.gain_linear;
                    } else {
                        let slot = self.acquire_voice_slot(reg.region.id, blob.id, timeline_sample);
                        let (mono_val, pan) = self.synthesize_harmonic_sample(
                            slot,
                            track,
                            blob,
                            local_pos,
                            timeline_sample,
                            settings,
                            eff_pitch_shift_st,
                            formant_ratio,
                        );
                        let ch_gain = stereo_pan_gain(pan, ch_idx, num_channels);
                        out += mono_val * ch_gain * eff_gain_linear * edge_fade;
                    }
                }
            }
            AlgorithmMode::Percussive => {
                for blob in &reg.blobs {
                    let shifted_start = blob.start_sample as i64 + blob.time_offset_samples;
                    let shifted_end = (blob.start_sample as i64
                        + blob.duration_samples as i64
                        + blob.end_offset_samples)
                        .max(shifted_start + 256);
                    if pos_i < shifted_start || pos_i >= shifted_end {
                        continue;
                    }
                    if blob.muted {
                        continue;
                    }
                    let eff_dur = (shifted_end - shifted_start) as f64;
                    let orig_dur = blob.duration_samples.max(1) as f64;
                    let local_pos = (src_pos - shifted_start as f64) * (orig_dur / eff_dur);
                    let edge_fade = boundary_fade(local_pos, orig_dur, 32.0);
                    let base_manual_shift_st =
                        blob.pitch_offset_semitones + blob.fine_cents / 100.0;
                    let (eff_pitch_shift_st, _eff_formant, eff_gain_linear) =
                        apply_soft_transitions(
                            local_pos,
                            orig_dur,
                            0.0,
                            blob.soft_prev,
                            blob.soft_next,
                            base_manual_shift_st,
                            blob.formant_shift_semitones,
                            blob.gain_linear,
                        );
                    let center_correction =
                        (blob.detected_midi.round() - blob.detected_midi) * settings.pitch_center;
                    let pitch_ratio = 2.0_f32.powf((eff_pitch_shift_st + center_correction) / 12.0);
                    // Preserve sharp initial ~8ms attack transient verbatim before blending into pitch-shifted body.
                    let attack_samples = (0.008 * reg.source_sample_rate).min(orig_dur * 0.25);
                    let raw = lerp_sample(src_ch, blob.start_sample as f64 + local_pos);
                    let sample = if (pitch_ratio - 1.0).abs() < 1e-4 || local_pos <= attack_samples
                    {
                        raw
                    } else {
                        let shifted = read_pitch_shifted_with_hann(
                            &self.hann,
                            src_ch,
                            blob,
                            local_pos,
                            pitch_ratio,
                        );
                        let blend = ((local_pos - attack_samples) / 64.0).clamp(0.0, 1.0) as f32;
                        raw * (1.0 - blend) + shifted * blend
                    };
                    out += sample * eff_gain_linear * edge_fade;
                }
            }
        }

        out
    }

    /// Evaluate the phase-continuous harmonic + formant oscillator bank for one voice slot
    /// with real-time Retune Speed, Humanize, and Flex-Tune / Natural Vibrato dynamics
    /// (cached per sample frame so stereo L/R share identical phase and cost).
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn synthesize_harmonic_sample(
        &mut self,
        slot: usize,
        track: &HarmonicTrack,
        blob: &RenderBlob,
        local_pos: f64,
        timeline_sample: i64,
        settings: PitchCorrectionSettings,
        manual_shift_st: f32,
        formant_ratio: f32,
    ) -> (f32, f32) {
        let voice = &mut self.voice_pool[slot];
        if voice.cached_sample_pos == timeline_sample {
            return (voice.cached_mono, voice.cached_pan);
        }

        if track.frames.is_empty() {
            voice.cached_sample_pos = timeline_sample;
            voice.cached_mono = 0.0;
            voice.cached_pan = 0.0;
            return (0.0, 0.0);
        }

        let sr = self.sample_rate as f32;
        let hop = track.hop_size.max(1) as f64;
        let half_win = track.window_size as f64 * 0.5;
        let max_frame = (track.frames.len() - 1) as f64;
        let frame_pos = ((local_pos - half_win) / hop).clamp(0.0, max_frame);
        let f0_idx = frame_pos.floor() as usize;
        let f1_idx = (f0_idx + 1).min(track.frames.len() - 1);
        let frac = (frame_pos - f0_idx as f64) as f32;

        let fr0 = &track.frames[f0_idx];
        let fr1 = &track.frames[f1_idx];

        let continuous = timeline_sample.checked_sub(1) == Some(voice.last_timeline_sample);
        if !continuous {
            for h in 0..MAX_HARMONICS {
                voice.phases[h] = (fr0.phases[h] / TAU).rem_euclid(1.0);
            }
        }

        // Compute dynamic instantaneous pitch correction from Retune Speed, Humanize & Flex-Tune.
        let inst_f0 = if fr0.f0_hz > 20.0 && fr1.f0_hz > 20.0 {
            fr0.f0_hz + (fr1.f0_hz - fr0.f0_hz) * frac
        } else if fr0.f0_hz > 20.0 {
            fr0.f0_hz
        } else {
            fr1.f0_hz
        };
        let amount = settings.pitch_center.clamp(0.0, 1.0);

        let corr_st = if amount > 1e-4 && inst_f0 > 20.0 {
            let inst_midi = hz_to_midi(inst_f0);
            let target_center = blob.detected_midi.round();
            let contour_dev = inst_midi - blob.detected_midi;

            // Flex-Tune / Natural Vibrato: allows vocal vibrato waves and bends to swing above
            // and below the target note instead of clamping them into a flat line.
            let flex = settings.flex_tune.clamp(0.0, 1.0);
            let allowed_dev = if flex <= 1e-4 {
                0.0
            } else {
                let zone = flex * 0.50; // up to ±50 cents at 100% Flex-Tune
                let abs_dev = contour_dev.abs();
                let preserved = if abs_dev <= zone {
                    abs_dev * flex
                } else {
                    zone * flex + (abs_dev - zone) * (0.25 * flex)
                };
                contour_dev.signum() * preserved
            };

            let desired_corr_st = ((target_center + allowed_dev) - inst_midi) * amount;

            // Retune Speed (0..400 ms) + Humanize (fast attack landing, slower sustain tracking).
            let note_elapsed_sec =
                (local_pos / f64::from(track.sample_rate.max(1.0))).max(0.0) as f32;
            let sustain_ramp = ((note_elapsed_sec - 0.06) / 0.18).clamp(0.0, 1.0);
            let tau_sec = (settings.retune_speed_ms.clamp(0.0, 400.0) / 1000.0)
                + settings.humanize.clamp(0.0, 1.0) * sustain_ramp * 0.35;

            if !continuous {
                voice.smoothed_corr_st = if tau_sec <= 0.002 {
                    desired_corr_st
                } else {
                    0.0
                };
            }
            if tau_sec <= 0.0005 {
                voice.smoothed_corr_st = desired_corr_st;
            } else {
                let alpha = 1.0 - (-1.0 / (tau_sec * sr)).exp();
                voice.smoothed_corr_st += (desired_corr_st - voice.smoothed_corr_st) * alpha;
            }
            voice.smoothed_corr_st
        } else {
            voice.smoothed_corr_st = 0.0;
            0.0
        };

        let pitch_ratio = 2.0_f32.powf((manual_shift_st + corr_st) / 12.0);

        let (mono, pan) = step_harmonic_oscillators(
            &self.cos_table,
            &mut voice.phases,
            fr0,
            fr1,
            frac,
            sr,
            pitch_ratio,
            formant_ratio,
        );

        voice.last_timeline_sample = timeline_sample;
        voice.cached_sample_pos = timeline_sample;
        voice.cached_mono = mono;
        voice.cached_pan = pan;
        (mono, pan)
    }

    /// Audition voice using the exact harmonic + formant + residual model so dragging/clicking
    /// previews both lead-vocal formant/sibilance preservation and isolated DNA harmony voices!
    fn sample_audition(&mut self, channel: usize, advance: bool) -> f32 {
        let Some(voice) = &mut self.audition else {
            return 0.0;
        };
        if voice.channels.is_empty() || voice.cursor >= voice.duration_samples {
            if advance {
                self.audition = None;
            }
            return 0.0;
        }

        let num_ch = voice.channels.len();
        let ch_idx = channel.min(num_ch - 1);
        let sr_ratio = voice.source_sample_rate / self.sample_rate;
        let local = voice.cursor as f64 * sr_ratio;
        let env = boundary_fade(voice.cursor as f64, voice.duration_samples as f64, 256.0);

        let sample = if let Some(track) = voice.harmonic_track.as_ref() {
            let mut s = 0.0_f32;
            // For monophonic Melodic audition, include the unshifted local sibilance/residual bed.
            // For Polyphonic DNA audition, play ONLY the isolated vocal harmony line cleanly!
            if voice.algorithm == AlgorithmMode::Melodic
                && let Some(res_ch) = voice.residual.get(ch_idx)
            {
                s += lerp_sample(res_ch, voice.start_sample as f64 + local);
            }
            if !track.frames.is_empty() {
                if voice.cached_cursor != voice.cursor {
                    let hop = track.hop_size.max(1) as f64;
                    let half_win = track.window_size as f64 * 0.5;
                    let max_frame = (track.frames.len() - 1) as f64;
                    let frame_pos = ((local - half_win) / hop).clamp(0.0, max_frame);
                    let f0_idx = frame_pos.floor() as usize;
                    let f1_idx = (f0_idx + 1).min(track.frames.len() - 1);
                    let frac = (frame_pos - f0_idx as f64) as f32;
                    let fr0 = &track.frames[f0_idx];
                    let fr1 = &track.frames[f1_idx];
                    if !voice.phases_initialized {
                        for h in 0..MAX_HARMONICS {
                            voice.phases[h] = (fr0.phases[h] / TAU).rem_euclid(1.0);
                        }
                        voice.phases_initialized = true;
                    }
                    let (mono, pan) = step_harmonic_oscillators(
                        &self.cos_table,
                        &mut voice.phases,
                        fr0,
                        fr1,
                        frac,
                        self.sample_rate as f32,
                        voice.pitch_ratio,
                        voice.formant_ratio,
                    );
                    voice.cached_cursor = voice.cursor;
                    voice.cached_mono = mono;
                    voice.cached_pan = pan;
                }
                s += voice.cached_mono * stereo_pan_gain(voice.cached_pan, ch_idx, num_ch);
            }
            s
        } else {
            let src_ch = &voice.channels[ch_idx];
            let pseudo_blob = RenderBlob {
                id: 0,
                start_sample: voice.start_sample,
                duration_samples: voice.duration_samples,
                detected_midi: 69.0,
                pitch_offset_semitones: 0.0,
                fine_cents: 0.0,
                formant_shift_semitones: 0.0,
                time_offset_samples: 0,
                end_offset_samples: 0,
                gain_linear: voice.gain,
                muted: false,
                kind: crate::model::BlobKind::Percussive,
                soft_prev: None,
                soft_next: None,
                harmonic_track: None,
            };
            read_pitch_shifted_with_hann(&self.hann, src_ch, &pseudo_blob, local, voice.pitch_ratio)
        };

        let out = sample * voice.gain * env;
        if advance {
            voice.cursor += 1;
            if voice.cursor >= voice.duration_samples {
                self.audition = None;
            }
        }
        out
    }

    /// Evaluate the piano keyboard reference voice (warm 4-harmonic decay, zero trig/allocs).
    fn sample_piano_key(&mut self, channel: usize, advance: bool) -> f32 {
        const HARM_AMP: [f32; 4] = [1.0, 0.34, 0.14, 0.06];
        const HARM_DECAY: [f32; 4] = [2.2, 4.8, 8.0, 12.0];

        let Some(voice) = &mut self.piano_key else {
            return 0.0;
        };
        let sr = self.sample_rate.max(1.0) as f32;
        if channel == 0 {
            let t = voice.elapsed_samples as f32 / sr;
            if t >= 1.6 || voice.release_gain < 1e-4 {
                voice.cached_sample = 0.0;
                if advance {
                    self.piano_key = None;
                }
                return 0.0;
            }

            let attack = (t / 0.004).min(1.0);
            let nyquist = sr * 0.45;
            let inv_sr = 1.0 / sr;

            let mut sum = 0.0_f32;
            for h in 0..4 {
                let fh = voice.freq_hz * (h + 1) as f32;
                if fh >= nyquist {
                    break;
                }
                let mut p = voice.phases[h] + fh * inv_sr;
                p -= p.floor();
                voice.phases[h] = p;
                let env = (-t * HARM_DECAY[h]).exp();
                sum += HARM_AMP[h] * env * lookup_cos(&self.cos_table, p);
            }

            voice.cached_sample = sum * attack * voice.release_gain * 0.24;
        }

        let out = voice.cached_sample;
        if advance {
            voice.elapsed_samples += 1;
            if voice.releasing {
                let release_coeff = (-1.0 / (0.09 * sr)).exp();
                voice.release_gain *= release_coeff;
            }
            if voice.elapsed_samples as f32 / sr >= 1.6 || voice.release_gain < 1e-4 {
                self.piano_key = None;
            }
        }
        out
    }

    /// Process a single audio sample (zero heap allocations).
    ///
    /// - When `daw_playing` is true and ARA/Transfer regions exist, renders regions at `daw_sample_pos + frame_offset`.
    /// - When `standalone_playing` is true and regions exist, renders regions and advances standalone cursor.
    /// - Otherwise mixes any active audition voice with pass-through input.
    #[allow(clippy::too_many_arguments)]
    pub fn render_sample(
        &mut self,
        daw_playing: bool,
        daw_sample_pos: i64,
        frame_offset: usize,
        channel: usize,
        is_last_channel: bool,
        input_sample: f32,
        settings: PitchCorrectionSettings,
        output_gain: f32,
    ) -> f32 {
        let has_regions = !self.plan.regions.is_empty();

        let (mut sample, rendered_region) = if daw_playing && has_regions {
            self.sample_regions_at(daw_sample_pos + frame_offset as i64, channel, settings)
        } else if self.standalone_playing && has_regions {
            let pos = self.standalone_position_samples;
            self.sample_regions_at(pos, channel, settings)
        } else {
            (0.0, false)
        };

        if !rendered_region {
            sample = input_sample;
        }

        sample += self.sample_audition(channel, is_last_channel);
        sample += self.sample_piano_key(channel, is_last_channel);

        if is_last_channel && self.standalone_playing && has_regions && !daw_playing {
            self.standalone_position_samples += 1;
            let total_samples =
                (self.plan.total_duration_seconds * self.sample_rate).round() as i64;
            let loop_end = if self.standalone_loop_end > self.standalone_loop_start {
                self.standalone_loop_end.min(total_samples)
            } else {
                total_samples
            };
            if loop_end > 0 && self.standalone_position_samples >= loop_end {
                if self.standalone_loop {
                    self.standalone_position_samples = self.standalone_loop_start.min(loop_end - 1);
                    self.reset_voice_continuity();
                } else {
                    self.standalone_playing = false;
                    self.standalone_position_samples = 0;
                    self.reset_voice_continuity();
                }
            }
        }

        (sample * output_gain).clamp(-4.0, 4.0)
    }
}

/// Step a phase-continuous harmonic oscillator bank by 1 sample with true spectral-envelope
/// formant preservation & independent formant shifting.
#[allow(clippy::too_many_arguments)]
#[inline]
fn step_harmonic_oscillators(
    cos_table: &[f32; COS_TABLE_LEN],
    phases: &mut [f32; MAX_HARMONICS],
    fr0: &crate::model::HarmonicFrame,
    fr1: &crate::model::HarmonicFrame,
    frac: f32,
    sample_rate: f32,
    pitch_ratio: f32,
    formant_ratio: f32,
) -> (f32, f32) {
    let f0_hz = if fr0.f0_hz > 20.0 && fr1.f0_hz > 20.0 {
        fr0.f0_hz + (fr1.f0_hz - fr0.f0_hz) * frac
    } else if fr0.f0_hz > 20.0 {
        fr0.f0_hz
    } else {
        fr1.f0_hz
    };
    let voiced = fr0.voiced_weight + (fr1.voiced_weight - fr0.voiced_weight) * frac;
    let pan = fr0.pan + (fr1.pan - fr0.pan) * frac;

    if f0_hz <= 20.0 || voiced <= 1e-4 {
        return (0.0, pan);
    }

    let apply_formant = (pitch_ratio - 1.0).abs() > 1e-4 || (formant_ratio - 1.0).abs() > 1e-4;
    let mut env_interp = [1e-6_f32; ENVELOPE_BINS];
    if apply_formant {
        if fr0.f0_hz > 20.0 && fr1.f0_hz > 20.0 {
            for b in 0..ENVELOPE_BINS {
                env_interp[b] = fr0.envelope[b] + (fr1.envelope[b] - fr0.envelope[b]) * frac;
            }
        } else if fr0.f0_hz > 20.0 {
            env_interp = fr0.envelope;
        } else {
            env_interp = fr1.envelope;
        }
    }

    let nyquist_stop = sample_rate * 0.45;
    let nyquist_taper = sample_rate * 0.40;
    let inv_sr = 1.0 / sample_rate;
    let inv_formant = 1.0 / formant_ratio.max(0.25);

    let mut sum = 0.0_f32;
    for (h, phase_slot) in phases.iter_mut().enumerate() {
        let orig_freq = f0_hz * (h + 1) as f32;
        let new_freq = orig_freq * pitch_ratio;
        if new_freq >= nyquist_stop {
            break;
        }

        let mut phase = *phase_slot + new_freq * inv_sr;
        phase -= phase.floor();
        *phase_slot = phase;

        let base_amp = fr0.amplitudes[h] + (fr1.amplitudes[h] - fr0.amplitudes[h]) * frac;
        if base_amp <= 1e-6 {
            continue;
        }

        let mut amp = base_amp;
        if apply_formant {
            let orig_e = eval_envelope(&env_interp, orig_freq);
            let warped_e = eval_envelope(&env_interp, new_freq * inv_formant);
            let formant_scale = (warped_e / (orig_e + 1e-6)).clamp(0.125, 8.0);
            amp *= formant_scale;
        }

        if new_freq > nyquist_taper {
            let aa = ((nyquist_stop - new_freq) / (nyquist_stop - nyquist_taper)).clamp(0.0, 1.0);
            amp *= aa;
        }

        sum += amp * lookup_cos(cos_table, phase);
    }

    (sum, pan)
}

#[inline]
fn lookup_cos(table: &[f32; COS_TABLE_LEN], phase01: f32) -> f32 {
    let idx_f = phase01 * COS_TABLE_LEN as f32;
    let i0 = (idx_f as usize) & (COS_TABLE_LEN - 1);
    let i1 = (i0 + 1) & (COS_TABLE_LEN - 1);
    let frac = idx_f - idx_f.floor();
    table[i0] + (table[i1] - table[i0]) * frac
}

#[inline]
fn stereo_pan_gain(pan: f32, channel: usize, num_channels: usize) -> f32 {
    if num_channels <= 1 {
        1.0
    } else if channel == 0 {
        (1.0 - pan).clamp(0.0, 2.0)
    } else if channel == 1 {
        (1.0 + pan).clamp(0.0, 2.0)
    } else {
        1.0
    }
}

#[inline]
fn read_pitch_shifted_with_hann(
    hann: &[f32; GRAIN_SAMPLES],
    src_ch: &[f32],
    blob: &RenderBlob,
    local_pos: f64,
    ratio: f32,
) -> f32 {
    if (ratio - 1.0).abs() < 1e-4 {
        return lerp_sample(src_ch, blob.start_sample as f64 + local_pos);
    }

    let pos_u = local_pos.max(0.0) as usize;
    let g0_origin = (pos_u / GRAIN_SAMPLES) * GRAIN_SAMPLES;
    let g0_phase = pos_u - g0_origin;
    let g0_read = blob.start_sample as f64
        + g0_origin as f64
        + (g0_phase as f64 - HALF_GRAIN as f64) * f64::from(ratio)
        + HALF_GRAIN as f64;
    let w0 = hann[g0_phase];

    let shifted = pos_u + HALF_GRAIN;
    let g1_origin = (shifted / GRAIN_SAMPLES) * GRAIN_SAMPLES;
    let g1_phase = shifted - g1_origin;
    let g1_center = g1_origin as f64 - HALF_GRAIN as f64;
    let g1_read = blob.start_sample as f64
        + g1_center
        + (g1_phase as f64 - HALF_GRAIN as f64) * f64::from(ratio)
        + HALF_GRAIN as f64;
    let w1 = hann[g1_phase];

    let min_bound = blob.start_sample as f64;
    let max_bound = (blob.start_sample + blob.duration_samples.saturating_sub(1)) as f64;
    let s0 = lerp_sample(src_ch, g0_read.clamp(min_bound, max_bound));
    let s1 = lerp_sample(src_ch, g1_read.clamp(min_bound, max_bound));
    s0 * w0 + s1 * w1
}

#[inline]
fn lerp_sample(buf: &[f32], pos: f64) -> f32 {
    if buf.is_empty() || pos < 0.0 {
        return 0.0;
    }
    let i0 = pos.floor() as usize;
    if i0 >= buf.len() {
        return 0.0;
    }
    let i1 = (i0 + 1).min(buf.len() - 1);
    let frac = (pos - i0 as f64) as f32;
    buf[i0] + (buf[i1] - buf[i0]) * frac
}

/// Exact continuous-integral COLA envelope matching `synthesize_exact_harmonic_blob`:
/// rises `C^2`-smoothly from `0 -> 1` over `[0..win_size]` and falls `1 -> 0` over
/// `[num_frames * hop_size .. num_frames * hop_size + win_size]`, partitioning unity
/// (`env_A + env_B == 1.0`) across adjacent overlapping note blobs with zero clicks.
#[inline]
fn cola_blob_envelope(local_pos: f64, num_frames: usize, win_size: usize, hop_size: usize) -> f32 {
    if num_frames == 0 || win_size == 0 || hop_size == 0 {
        return 1.0;
    }
    let w = win_size as f64;
    let span = (num_frames * hop_size) as f64;
    let u_hi = (local_pos / w).clamp(0.0, 1.0);
    let u_lo = ((local_pos - span) / w).clamp(0.0, 1.0);
    let cdf = |u: f64| u - (std::f64::consts::TAU * u).sin() / std::f64::consts::TAU;
    (cdf(u_hi) - cdf(u_lo)).clamp(0.0, 1.0) as f32
}

/// Whole-blob check: returns `true` when either soft-linked neighbor has a different
/// pitch shift, formant shift, or gain than `blob`, requiring phase-continuous synthesis
/// across the entire blob (never switching mid-blob to `orig_harmonic_channels`).
#[inline]
fn blob_has_soft_neighbor_delta(
    blob: &RenderBlob,
    self_pitch_st: f32,
    self_formant_st: f32,
    self_gain: f32,
) -> bool {
    let differs = |tr: SoftTransition| {
        (tr.neighbor_pitch_shift_st - self_pitch_st).abs() > 1e-4
            || (tr.neighbor_formant_shift_st - self_formant_st).abs() > 1e-4
            || (tr.neighbor_gain_linear - self_gain).abs() > 1e-4
    };
    blob.soft_prev.is_some_and(differs) || blob.soft_next.is_some_and(differs)
}

/// Smoothly blend pitch, formant, and linear gain across soft-separated boundaries
/// anchored at `half_win` (the 50% COLA crossfade midpoint for harmonic tracks, or `0` for
/// percussive blobs). No transitions occur across hard separations (`None`).
#[inline]
#[allow(clippy::too_many_arguments)]
fn apply_soft_transitions(
    local_pos: f64,
    orig_dur: f64,
    half_win: f64,
    soft_prev: Option<SoftTransition>,
    soft_next: Option<SoftTransition>,
    self_pitch_st: f32,
    self_formant_st: f32,
    self_gain: f32,
) -> (f32, f32, f32) {
    let mut pitch = self_pitch_st;
    let mut formant = self_formant_st;
    let mut gain = self_gain;

    if let Some(tr) = soft_prev {
        let trans = f64::from(tr.transition_samples).max(1.0);
        if local_pos < half_win + trans {
            let w = if local_pos <= half_win {
                0.5_f32
            } else {
                let u = ((local_pos - half_win) / trans).clamp(0.0, 1.0) as f32;
                0.25 + 0.25 * (std::f32::consts::PI * u).cos()
            };
            pitch += (tr.neighbor_pitch_shift_st - self_pitch_st) * w;
            formant += (tr.neighbor_formant_shift_st - self_formant_st) * w;
            gain += (tr.neighbor_gain_linear - self_gain) * w;
        }
    }

    let rem = orig_dur - local_pos;
    if let Some(tr) = soft_next {
        let trans = f64::from(tr.transition_samples).max(1.0);
        if rem < half_win + trans {
            let w = if rem <= half_win {
                0.5_f32
            } else {
                let u = ((rem - half_win) / trans).clamp(0.0, 1.0) as f32;
                0.25 + 0.25 * (std::f32::consts::PI * u).cos()
            };
            pitch += (tr.neighbor_pitch_shift_st - self_pitch_st) * w;
            formant += (tr.neighbor_formant_shift_st - self_formant_st) * w;
            gain += (tr.neighbor_gain_linear - self_gain) * w;
        }
    }

    (pitch, formant, gain)
}

#[inline]
fn boundary_fade(pos: f64, len: f64, ramp: f64) -> f32 {
    let r = ramp.min(len * 0.25).max(1.0);
    let fade_in = (pos / r).clamp(0.0, 1.0);
    let fade_out = ((len - pos) / r).clamp(0.0, 1.0);
    let lin = fade_in.min(fade_out) as f32;
    // Raised-cosine ramp for smooth click-free transitions.
    0.5 - 0.5 * (std::f32::consts::PI * lin).cos()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{AnalysisConfig, analyze_audio_source_full, apply_analysis_result};
    use crate::dsp::fft::{Complex32, Radix2Fft, hann_window};
    use crate::model::{
        AudioModificationData, AudioSourceData, BlobKind, NoteBlobEdit, PlaybackRegionData,
        SoralusDocument,
    };
    use std::collections::BTreeMap;

    fn render_document_mono(
        doc: &SoralusDocument,
        sr: f64,
        len: usize,
        pitch_center: f32,
        global_formant: f32,
    ) -> Vec<f32> {
        render_document_with_settings(
            doc,
            sr,
            len,
            PitchCorrectionSettings::with_pitch_and_formant(pitch_center, global_formant),
        )
    }

    fn render_document_with_settings(
        doc: &SoralusDocument,
        sr: f64,
        len: usize,
        settings: PitchCorrectionSettings,
    ) -> Vec<f32> {
        let mut engine = RenderEngine::new(sr);
        engine.set_plan(doc.build_render_plan());
        engine.apply_command(AudioCommand::StandaloneSetLoop {
            enabled: false,
            start_samples: 0,
            end_samples: len as i64,
        });
        engine.apply_command(AudioCommand::StandalonePlay);
        (0..len)
            .map(|i| engine.render_sample(false, 0, i, 0, true, 0.0, settings, 1.0))
            .collect()
    }

    fn band_energy_at_hz(samples: &[f32], sr: f32, target_hz: f32, half_bw_hz: f32) -> f32 {
        let size = 8192usize
            .min(samples.len().next_power_of_two() / 2)
            .max(512);
        let fft = Radix2Fft::new(size);
        let win = hann_window(size);
        let start = samples.len().saturating_sub(size) / 2;
        let mut buf: Vec<Complex32> = (0..size)
            .map(|i| Complex32::new(samples[start + i] * win[i], 0.0))
            .collect();
        fft.fft(&mut buf);
        let bin_hz = sr / size as f32;
        let lo = ((target_hz - half_bw_hz) / bin_hz).floor().max(1.0) as usize;
        let hi = ((target_hz + half_bw_hz) / bin_hz)
            .ceil()
            .min((size / 2) as f32) as usize;
        buf[lo..=hi].iter().map(|c| c.norm_sq()).sum()
    }

    fn spectral_centroid_hz(samples: &[f32], sr: f32) -> f32 {
        let size = 2048usize;
        let fft = Radix2Fft::new(size);
        let win = hann_window(size);
        let start = samples.len().saturating_sub(size) / 2;
        let mut buf: Vec<Complex32> = (0..size)
            .map(|i| Complex32::new(samples[start + i] * win[i], 0.0))
            .collect();
        fft.fft(&mut buf);
        let bin_hz = sr / size as f32;
        let mut num = 0.0_f32;
        let mut den = 0.0_f32;
        for (k, c) in buf.iter().take(size / 2).enumerate().skip(1) {
            let m = c.norm();
            num += k as f32 * bin_hz * m;
            den += m;
        }
        if den > 1e-9 { num / den } else { 0.0 }
    }

    fn build_single_source_doc(src: AudioSourceData) -> SoralusDocument {
        let dur = src.duration_seconds();
        let id = src.id;
        let mut doc = SoralusDocument::default();
        doc.sources.insert(id, src);
        doc.modifications.insert(
            id,
            AudioModificationData {
                id,
                source_id: id,
                name: "mod".into(),
                edits: BTreeMap::new(),
            },
        );
        doc.regions.insert(
            id,
            PlaybackRegionData {
                id,
                modification_id: id,
                start_in_playback_seconds: 0.0,
                duration_in_playback_seconds: dur,
                start_in_modification_seconds: 0.0,
            },
        );
        doc
    }

    #[test]
    fn exact_reconstruction_at_identity_is_bit_transparent() {
        let sr = 48_000.0;
        let len = (sr * 0.4) as usize;
        let orig: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 / sr as f32;
                0.4 * (TAU * 220.0 * t).sin() + 0.18 * (TAU * 440.0 * t).sin()
            })
            .collect();
        let mut src = AudioSourceData::new(1, "identity".into(), sr, vec![orig.clone()]);
        let res = analyze_audio_source_full(
            &src,
            AnalysisConfig::for_algorithm(AlgorithmMode::Melodic),
            |_| {},
        );
        apply_analysis_result(&mut src, AlgorithmMode::Melodic, res);
        let doc = build_single_source_doc(src);

        let rendered = render_document_mono(&doc, sr, len, 0.0, 0.0);
        let sig_pow: f32 = orig.iter().map(|&x| x * x).sum();
        let err_pow: f32 = orig
            .iter()
            .zip(rendered.iter())
            .map(|(a, b)| (a - b) * (a - b))
            .sum();
        let snr_db = 10.0 * (sig_pow / err_pow.max(1e-12)).log10();
        assert!(
            snr_db > 90.0,
            "expected bit-transparent identity reconstruction SNR > 90 dB, got {snr_db:.2} dB"
        );
    }

    #[test]
    fn sibilance_separation_preserves_consonant_pitch_when_shifting_vowel_plus_4_semitones() {
        let sr = 48_000.0;
        let vowel_len = (sr * 0.35) as usize;
        let sib_len = (sr * 0.25) as usize;
        let total = vowel_len + sib_len;
        let mut samples = vec![0.0_f32; total];

        // Segment 1: Voiced vowel at 220 Hz + harmonics.
        for (i, slot) in samples.iter_mut().take(vowel_len).enumerate() {
            let t = i as f32 / sr as f32;
            let env = (i as f32 / 400.0).min(1.0) * ((vowel_len - i) as f32 / 400.0).min(1.0);
            let mut s = 0.0_f32;
            for h in 1..=6usize {
                s += (0.35 / h as f32) * (TAU * 220.0 * h as f32 * t).sin();
            }
            *slot = s * env;
        }

        // Segment 2: High-frequency sibilant "S" burst (band-limited 6.5..8.5 kHz noise).
        let mut seed = 0xCAFE_BABE_u32;
        for (j, slot) in samples.iter_mut().skip(vowel_len).enumerate() {
            let t = j as f32 / sr as f32;
            let env = (j as f32 / 300.0).min(1.0) * ((sib_len - j) as f32 / 300.0).min(1.0);
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n1 = ((seed >> 9) as f32 / (1u32 << 23) as f32) * 2.0 - 1.0;
            // Amplitude-modulated carrier at 7500 Hz produces clean 6.5..8.5 kHz sibilant noise.
            *slot = 0.35 * n1 * (TAU * 7500.0 * t).sin() * env;
        }

        let orig_sib_centroid = spectral_centroid_hz(&samples[vowel_len..], sr as f32);

        let mut src = AudioSourceData::new(2, "vox_s".into(), sr, vec![samples]);
        let res = analyze_audio_source_full(
            &src,
            AnalysisConfig::for_algorithm(AlgorithmMode::Melodic),
            |_| {},
        );
        assert!(
            !res.sibilance_regions.is_empty(),
            "expected sibilance detector to flag the 'S' consonant burst"
        );
        apply_analysis_result(&mut src, AlgorithmMode::Melodic, res);

        let mut doc = build_single_source_doc(src);
        let blob_ids: Vec<u64> = doc.sources[&2]
            .detected_blobs
            .iter()
            .map(|b| b.id)
            .collect();
        assert_ne!(blob_ids, Vec::<u64>::new());
        for bid in blob_ids {
            doc.modifications.get_mut(&2).unwrap().edits.insert(
                bid,
                NoteBlobEdit {
                    blob_id: bid,
                    pitch_offset_semitones: 4.0,
                    fine_cents: 0.0,
                    formant_shift_semitones: 0.0,
                    time_offset_samples: 0,
                    end_offset_samples: 0,
                    gain_db: 0.0,
                    muted: false,
                },
            );
        }

        let rendered = render_document_mono(&doc, sr, total, 0.0, 0.0);

        // Check voiced vowel shifted to 220 * 2^(4/12) ≈ 277.18 Hz!
        let target_hz = 220.0 * 2.0_f32.powf(4.0 / 12.0);
        let e_shifted = band_energy_at_hz(&rendered[..vowel_len], sr as f32, target_hz, 20.0);
        let e_orig_f0 = band_energy_at_hz(&rendered[..vowel_len], sr as f32, 220.0, 20.0);
        assert!(
            e_shifted > e_orig_f0 * 4.0,
            "expected voiced vowel to shift to {target_hz:.1} Hz (e_shifted={e_shifted}, e_orig={e_orig_f0})"
        );

        // Check sibilant "S" burst stayed at its natural pitch (not shifted up +26%!).
        let out_sib_centroid = spectral_centroid_hz(&rendered[vowel_len..], sr as f32);
        assert!(
            (out_sib_centroid - orig_sib_centroid).abs() < 400.0,
            "expected sibilance centroid ~{orig_sib_centroid:.0} Hz untouched, got {out_sib_centroid:.0} Hz"
        );
    }

    #[test]
    fn formant_modeling_preserves_vocal_formant_across_wide_interval_and_shifts_on_demand() {
        let sr = 48_000.0;
        let len = (sr * 0.45) as usize;
        // 200 Hz vowel with strong formant resonance centered at 800 Hz (bandwidth ~220 Hz).
        let f0 = 200.0_f32;
        let formant_center = 800.0_f32;
        let samples: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 / sr as f32;
                let env = (i as f32 / 500.0).min(1.0) * ((len - i) as f32 / 500.0).min(1.0);
                let mut s = 0.0_f32;
                for h in 1..=14usize {
                    let hz = f0 * h as f32;
                    let d = (hz - formant_center) / 220.0;
                    let amp = 0.04 + 0.42 * (-0.5 * d * d).exp();
                    s += amp * (TAU * hz * t).sin();
                }
                s * env
            })
            .collect();

        let mut src = AudioSourceData::new(3, "formant_vowel".into(), sr, vec![samples]);
        let res = analyze_audio_source_full(
            &src,
            AnalysisConfig::for_algorithm(AlgorithmMode::Melodic),
            |_| {},
        );
        apply_analysis_result(&mut src, AlgorithmMode::Melodic, res);
        let mut doc = build_single_source_doc(src);
        let bid = doc.sources[&3].detected_blobs[0].id;

        // Shift pitch +7 semitones (perfect fifth -> ~299.66 Hz) with formant shift = 0.0.
        doc.modifications.get_mut(&3).unwrap().edits.insert(
            bid,
            NoteBlobEdit {
                blob_id: bid,
                pitch_offset_semitones: 7.0,
                fine_cents: 0.0,
                formant_shift_semitones: 0.0,
                time_offset_samples: 0,
                end_offset_samples: 0,
                gain_db: 0.0,
                muted: false,
            },
        );
        let preserved = render_document_mono(&doc, sr, len, 0.0, 0.0);
        // With formant preservation: harmonic near 800–900 Hz (h=3 at ~900 Hz) dominates h=4 (~1200 Hz).
        let e_around_800 = band_energy_at_hz(&preserved, sr as f32, 899.0, 60.0);
        let e_shifted_up = band_energy_at_hz(&preserved, sr as f32, 1199.0, 60.0);
        assert!(
            e_around_800 > e_shifted_up * 2.0,
            "expected preserved formant peak near 800-900 Hz to dominate 1200 Hz ({e_around_800} vs {e_shifted_up})"
        );

        // Now apply global DAW Formant Shift = +5.0 semitones: formant peak shifts upward!
        let formant_up = render_document_mono(&doc, sr, len, 0.0, 5.0);
        let c_preserved = spectral_centroid_hz(&preserved, sr as f32);
        let c_up = spectral_centroid_hz(&formant_up, sr as f32);
        assert!(
            c_up > c_preserved + 100.0,
            "expected +5 st formant shift to raise spectral centroid ({c_preserved:.0} -> {c_up:.0} Hz)"
        );
    }

    #[test]
    fn dna_polyphony_mutes_and_retunes_individual_vocal_harmony_lines_independently() {
        let sr = 48_000.0;
        let len = (sr * 0.6) as usize;
        // 3-part vocal harmony: Baritone C3 (130.81), Tenor G3 (196.00), Alto E4 (329.63)
        let harmony_hz = [130.81_f32, 196.00, 329.63];
        let samples: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 / sr as f32;
                let env = (i as f32 / 800.0).min(1.0) * ((len - i) as f32 / 800.0).min(1.0);
                let mut sum = 0.0_f32;
                for &f0 in &harmony_hz {
                    for h in 1..=6usize {
                        sum += (0.20 / (h as f32).powf(0.85)) * (TAU * f0 * h as f32 * t).sin();
                    }
                }
                sum * env
            })
            .collect();

        let mut src = AudioSourceData::new(4, "dna_vocal_harmony".into(), sr, vec![samples]);
        let res = analyze_audio_source_full(
            &src,
            AnalysisConfig::for_algorithm(AlgorithmMode::PolyphonicDna),
            |_| {},
        );
        apply_analysis_result(&mut src, AlgorithmMode::PolyphonicDna, res);
        let mut doc = build_single_source_doc(src);

        let orig_render = render_document_mono(&doc, sr, len, 0.0, 0.0);
        let original_fifth_energy = band_energy_at_hz(&orig_render, sr as f32, 196.0, 18.0);
        let original_root_energy = band_energy_at_hz(&orig_render, sr as f32, 130.81, 18.0);

        // Locate G3 (MIDI ~55) and E4 (MIDI ~64) blobs.
        let g3_id = doc.sources[&4]
            .detected_blobs
            .iter()
            .find(|b| (b.detected_midi - 55.0).abs() < 0.6)
            .expect("G3 blob")
            .id;
        let e4_id = doc.sources[&4]
            .detected_blobs
            .iter()
            .find(|b| (b.detected_midi - 64.0).abs() < 0.6)
            .expect("E4 blob")
            .id;

        // 1. Mute G3 while leaving C3 and E4 untouched!
        doc.modifications.get_mut(&4).unwrap().edits.insert(
            g3_id,
            NoteBlobEdit {
                blob_id: g3_id,
                pitch_offset_semitones: 0.0,
                fine_cents: 0.0,
                formant_shift_semitones: 0.0,
                time_offset_samples: 0,
                end_offset_samples: 0,
                gain_db: 0.0,
                muted: true,
            },
        );
        let muted_render = render_document_mono(&doc, sr, len, 0.0, 0.0);
        let muted_fifth_energy = band_energy_at_hz(&muted_render, sr as f32, 196.0, 18.0);
        let muted_root_energy = band_energy_at_hz(&muted_render, sr as f32, 130.81, 18.0);
        let drop_db = 10.0 * (original_fifth_energy / muted_fifth_energy.max(1e-12)).log10();
        assert!(
            drop_db > 15.0,
            "expected muting G3 to attenuate 196 Hz by > 15 dB, got {drop_db:.1} dB"
        );
        assert!(
            muted_root_energy > original_root_energy * 0.6,
            "expected C3 to remain intact when G3 is muted ({muted_root_energy} vs {original_root_energy})"
        );

        // 2. Unmute G3 and retune E4 (+1 semitone -> F4 ~349.23 Hz)!
        doc.modifications.get_mut(&4).unwrap().edits.clear();
        doc.modifications.get_mut(&4).unwrap().edits.insert(
            e4_id,
            NoteBlobEdit {
                blob_id: e4_id,
                pitch_offset_semitones: 1.0,
                fine_cents: 0.0,
                formant_shift_semitones: 0.0,
                time_offset_samples: 0,
                end_offset_samples: 0,
                gain_db: 0.0,
                muted: false,
            },
        );
        let retuned_render = render_document_mono(&doc, sr, len, 0.0, 0.0);
        let f4_e = band_energy_at_hz(&retuned_render, sr as f32, 349.23, 8.0);
        let old_e4_e = band_energy_at_hz(&retuned_render, sr as f32, 329.63, 8.0);
        let kept_fifth_energy = band_energy_at_hz(&retuned_render, sr as f32, 196.0, 12.0);
        assert!(
            f4_e > old_e4_e * 8.0,
            "expected retuned E4 -> F4 (~349 Hz) to dominate old E4 ({f4_e} vs {old_e4_e})"
        );
        assert!(
            kept_fifth_energy > original_fifth_energy * 0.6,
            "expected G3 to remain intact when E4 is retuned"
        );
    }

    #[test]
    fn renders_pitch_shifted_region_without_nans() {
        let sr = 48_000.0;
        let len = 4800;
        let samples: Vec<f32> = (0..len)
            .map(|i| 0.5 * (TAU * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        let mut src = AudioSourceData::new(1, "tone".into(), sr, vec![samples]);
        src.detected_blobs.push(crate::model::NoteBlob {
            id: 1,
            source_id: 1,
            start_sample: 0,
            duration_samples: len,
            detected_midi: 69.0,
            pitch_offset_semitones: 5.0,
            fine_cents: 0.0,
            formant_shift_semitones: 0.0,
            time_offset_samples: 0,
            end_offset_samples: 0,
            gain_db: 0.0,
            muted: false,
            rms_level: 0.5,
            sibilance_ratio: 0.0,
            kind: BlobKind::Melodic,
            pitch_contour: vec![69.0; 16],
            harmonic_track: None,
        });

        let doc = build_single_source_doc(src);
        let mut engine = RenderEngine::new(sr);
        engine.set_plan(doc.build_render_plan());
        engine.apply_command(AudioCommand::StandalonePlay);

        let mut peak = 0.0_f32;
        for i in 0..1024 {
            let s = engine.render_sample(
                false,
                0,
                i,
                0,
                true,
                0.0,
                PitchCorrectionSettings::default(),
                1.0,
            );
            assert!(s.is_finite());
            peak = peak.max(s.abs());
        }
        assert!(peak > 0.1, "expected audible output, got peak {peak}");
    }

    #[test]
    fn daw_transport_sync_passthrough_and_audition_preview() {
        let sr = 48_000.0;
        let len = 4800;
        let samples: Vec<f32> = (0..len)
            .map(|i| 0.4 * (TAU * 330.0 * i as f32 / sr as f32).sin())
            .collect();
        let src = AudioSourceData::new(1, "vox".into(), sr, vec![samples.clone()]);

        let mut doc = SoralusDocument::default();
        doc.sources.insert(1, src);
        doc.modifications.insert(
            1,
            AudioModificationData {
                id: 1,
                source_id: 1,
                name: "mod".into(),
                edits: BTreeMap::new(),
            },
        );
        doc.regions.insert(
            1,
            PlaybackRegionData {
                id: 1,
                modification_id: 1,
                start_in_playback_seconds: 1.0,
                duration_in_playback_seconds: 0.1,
                start_in_modification_seconds: 0.0,
            },
        );

        let mut engine = RenderEngine::new(sr);
        engine.set_plan(doc.build_render_plan());

        let pass = engine.render_sample(
            true,
            0,
            0,
            0,
            true,
            0.25,
            PitchCorrectionSettings::default(),
            1.0,
        );
        assert!((pass - 0.25).abs() < 1e-6);

        let mut daw_peak = 0.0_f32;
        for i in 0..512 {
            let s = engine.render_sample(
                true,
                48_000,
                i,
                0,
                true,
                0.0,
                PitchCorrectionSettings::default(),
                1.0,
            );
            daw_peak = daw_peak.max(s.abs());
        }
        assert!(
            daw_peak > 0.1,
            "expected DAW region playback, got {daw_peak}"
        );

        let arc_samples = Arc::new(vec![samples]);
        engine.apply_command(AudioCommand::AuditionBlob {
            channels: Arc::clone(&arc_samples),
            residual: arc_samples,
            harmonic_track: None,
            algorithm: AlgorithmMode::Melodic,
            source_sample_rate: sr,
            start_sample: 0,
            duration_samples: 512,
            pitch_ratio: 1.25,
            formant_ratio: 1.0,
            gain: 1.0,
        });
        let mut aud_peak = 0.0_f32;
        for i in 0..512 {
            let s = engine.render_sample(
                false,
                0,
                i,
                0,
                true,
                0.0,
                PitchCorrectionSettings::default(),
                1.0,
            );
            aud_peak = aud_peak.max(s.abs());
        }
        assert!(
            aud_peak > 0.05,
            "expected audible audition preview, got {aud_peak}"
        );
        let post = engine.render_sample(
            false,
            0,
            0,
            0,
            true,
            0.0,
            PitchCorrectionSettings::default(),
            1.0,
        );
        assert!(post.abs() < 1e-6);
    }

    #[test]
    fn one_shot_standalone_stops_at_end_of_timeline() {
        let sr = 48_000.0;
        let len = 480;
        let src = AudioSourceData::new(1, "short".into(), sr, vec![vec![0.2; len]]);
        let doc = build_single_source_doc(src);

        let mut engine = RenderEngine::new(sr);
        engine.set_plan(doc.build_render_plan());
        engine.apply_command(AudioCommand::StandaloneSetLoop {
            enabled: false,
            start_samples: 0,
            end_samples: len as i64,
        });
        engine.apply_command(AudioCommand::StandalonePlay);
        for i in 0..len + 10 {
            let _ = engine.render_sample(
                false,
                0,
                i,
                0,
                true,
                0.0,
                PitchCorrectionSettings::default(),
                1.0,
            );
        }
        assert!(!engine.standalone_playing());
        assert_eq!(engine.standalone_position_samples(), 0);
    }

    #[test]
    fn retune_speed_humanize_and_flex_tune_shape_vocal_vibrato_correctly() {
        let sr = 48_000.0;
        let len = (sr * 0.7) as usize;
        // Sung vocal 25 cents sharp around A4 (69.25) with natural ±35 cent 5.5 Hz vibrato.
        let mut phase = 0.0_f64;
        let mut samples = Vec::with_capacity(len);
        for i in 0..len {
            let t = i as f64 / sr;
            let env = (i as f32 / 600.0).min(1.0) * ((len - i) as f32 / 600.0).min(1.0);
            let vib_st = 0.35 * (std::f64::consts::TAU * 5.5 * t).sin();
            let hz = 440.0 * 2.0_f64.powf((0.25 + vib_st) / 12.0);
            phase += std::f64::consts::TAU * hz / sr;
            let s = 0.45 * (phase as f32).sin() + 0.18 * (2.0 * phase as f32).sin();
            samples.push(s * env);
        }

        let mut src = AudioSourceData::new(50, "vibrato_vox".into(), sr, vec![samples]);
        let res = analyze_audio_source_full(
            &src,
            AnalysisConfig::for_algorithm(AlgorithmMode::Melodic),
            |_| {},
        );
        apply_analysis_result(&mut src, AlgorithmMode::Melodic, res);
        let doc = build_single_source_doc(src);

        // 1. Hard-Tune (0 ms Retune Speed, 0% Humanize, 0% Flex-Tune, 100% Center) flattens vibrato.
        let hard = render_document_with_settings(
            &doc,
            sr,
            len,
            PitchCorrectionSettings {
                pitch_center: 1.0,
                retune_speed_ms: 0.0,
                humanize: 0.0,
                flex_tune: 0.0,
                formant_shift_semitones: 0.0,
            },
        );
        // 2. Flex-Tune (0 ms Retune Speed, 0% Humanize, 100% Flex-Tune, 100% Center) preserves vibrato while centering A4.
        let flexed = render_document_with_settings(
            &doc,
            sr,
            len,
            PitchCorrectionSettings {
                pitch_center: 1.0,
                retune_speed_ms: 0.0,
                humanize: 0.0,
                flex_tune: 1.0,
                formant_shift_semitones: 0.0,
            },
        );
        // 3. Humanized (2 ms Retune Speed, 100% Humanize, 0% Flex-Tune, 100% Center) preserves sustained vibrato vs hard-tune.
        let humanized = render_document_with_settings(
            &doc,
            sr,
            len,
            PitchCorrectionSettings {
                pitch_center: 1.0,
                retune_speed_ms: 2.0,
                humanize: 1.0,
                flex_tune: 0.0,
                formant_shift_semitones: 0.0,
            },
        );

        let contour_std = |audio: Vec<f32>| -> (f32, f32) {
            let s = AudioSourceData::new(99, "out".into(), sr, vec![audio]);
            let blobs = analyze_audio_source_full(
                &s,
                AnalysisConfig::for_algorithm(AlgorithmMode::Melodic),
                |_| {},
            )
            .blobs;
            let blob = &blobs[0];
            let n = blob.pitch_contour.len();
            let slice = &blob.pitch_contour[n / 4..(3 * n / 4).max(n / 4 + 1)];
            let mean = slice.iter().sum::<f32>() / slice.len().max(1) as f32;
            let var = slice.iter().map(|&p| (p - mean) * (p - mean)).sum::<f32>()
                / slice.len().max(1) as f32;
            (blob.detected_midi, var.sqrt())
        };

        let (hard_center, hard_std) = contour_std(hard);
        let (flex_center, flex_std) = contour_std(flexed);
        let (_human_center, human_std) = contour_std(humanized);

        assert!(
            (hard_center - 69.0).abs() < 0.15,
            "hard-tune should snap center to A4 (69.0), got {hard_center}"
        );
        assert!(
            (flex_center - 69.0).abs() < 0.15,
            "flex-tune should still center perceived pitch on A4 (69.0), got {flex_center}"
        );
        assert!(
            flex_std > hard_std * 2.5,
            "Flex-Tune 100% should preserve natural vibrato (flex_std={flex_std:.4} vs hard_std={hard_std:.4})"
        );
        assert!(
            human_std > hard_std * 1.8,
            "Humanize 100% should preserve sustained vibrato vs hard-tune (human_std={human_std:.4} vs hard_std={hard_std:.4})"
        );
    }

    #[test]
    fn seeking_across_longer_track_after_short_track_and_stop_silences_audio() {
        let sr = 48_000.0;
        let short_len = (sr * 0.5) as usize;
        let long_len = (sr * 3.0) as usize;

        let short_src =
            AudioSourceData::new(1, "short".into(), sr, vec![vec![0.25_f32; short_len]]);
        let short_doc = build_single_source_doc(short_src);

        // Build a 3-second file with distinct silence in the middle (1.0s..2.0s) and tone at 2.0s..3.0s.
        let mut long_samples = vec![0.0_f32; long_len];
        for (i, slot) in long_samples.iter_mut().enumerate() {
            let t = i as f32 / sr as f32;
            if t < 1.0 {
                *slot = 0.4 * (TAU * 220.0 * t).sin();
            } else if t >= 2.0 {
                *slot = 0.6 * (TAU * 440.0 * t).sin();
            }
        }
        let long_src = AudioSourceData::new(2, "long".into(), sr, vec![long_samples]);
        let long_doc = build_single_source_doc(long_src);

        let mut engine = RenderEngine::new(44_100.0);
        engine.set_plan(short_doc.build_render_plan());
        // Switch sample rate (e.g. macOS CoreAudio 48 kHz) and load a longer track.
        engine.set_sample_rate(sr);
        engine.set_plan(long_doc.build_render_plan());
        engine.apply_command(AudioCommand::StandalonePlay);

        // Seek past the old 0.5s track length into the 1.2s silent section; must NOT wrap to 0:00!
        let seek_silent = (sr * 1.2) as i64;
        engine.apply_command(AudioCommand::StandaloneSeek(seek_silent));
        let settings = PitchCorrectionSettings::default();
        let mut max_amp = 0.0_f32;
        for i in 0..512 {
            let s = engine.render_sample(false, 0, i, 0, true, 0.0, settings, 1.0);
            max_amp = max_amp.max(s.abs());
        }
        assert!(
            max_amp < 1e-4,
            "expected silence after seeking to 1.2s (not wrapping to 0:00), got max_amp={max_amp}"
        );
        assert_eq!(engine.standalone_position_samples(), seek_silent + 512);

        // Seek into the 2.2s loud section; must immediately render the 440 Hz tone.
        let seek_loud = (sr * 2.2) as i64;
        engine.apply_command(AudioCommand::StandaloneSeek(seek_loud));
        let mut loud_peak = 0.0_f32;
        for i in 0..512 {
            let s = engine.render_sample(false, 0, i, 0, true, 0.0, settings, 1.0);
            loud_peak = loud_peak.max(s.abs());
        }
        assert!(
            loud_peak > 0.3,
            "expected audio at 2.2s after seek, got loud_peak={loud_peak}"
        );

        // Seeking to or past the end stops playback cleanly instead of wrapping to 0:00.
        engine.apply_command(AudioCommand::StandaloneSeek(long_len as i64 + 10_000));
        assert!(!engine.standalone_playing());
        assert_eq!(engine.standalone_position_samples(), long_len as i64);

        // StandaloneStop immediately silences playback.
        engine.apply_command(AudioCommand::StandaloneSeek(0));
        engine.apply_command(AudioCommand::StandalonePlay);
        engine.apply_command(AudioCommand::StandaloneStop);
        assert!(!engine.standalone_playing());
        let stopped_peak = (0..256)
            .map(|i| {
                engine
                    .render_sample(false, 0, i, 0, true, 0.0, settings, 1.0)
                    .abs()
            })
            .fold(0.0_f32, f32::max);
        assert!(
            stopped_peak < 1e-6,
            "expected silence when stopped, got {stopped_peak}"
        );
    }

    #[test]
    fn piano_key_audition_plays_correct_pitch_and_releases_cleanly() {
        let sr = 48_000.0;
        let mut engine = RenderEngine::new(sr);
        let settings = PitchCorrectionSettings::default();

        // Trigger A4 (MIDI 69 = 440 Hz) even with no loaded audio regions.
        engine.apply_command(AudioCommand::AuditionPianoKey { midi_note: 69 });
        let tone: Vec<f32> = (0..8192)
            .map(|i| engine.render_sample(false, 0, i, 0, true, 0.0, settings, 1.0))
            .collect();

        let e_440 = band_energy_at_hz(&tone, sr as f32, 440.0, 20.0);
        let e_300 = band_energy_at_hz(&tone, sr as f32, 300.0, 20.0);
        assert!(
            e_440 > e_300 * 20.0 && e_440 > 1.0,
            "expected strong 440 Hz tone for MIDI 69 (e_440={e_440}, e_300={e_300})"
        );

        // Releasing the key fades smoothly to silence.
        engine.apply_command(AudioCommand::StopPianoKey);
        let mut tail_peak = 0.0_f32;
        for i in 0..(sr as usize) {
            let s = engine.render_sample(false, 0, i, 0, true, 0.0, settings, 1.0);
            if i > (sr * 0.9) as usize {
                tail_peak = tail_peak.max(s.abs());
            }
        }
        assert!(
            tail_peak < 1e-4,
            "expected piano key voice to decay to silence after release, got {tail_peak}"
        );
    }

    #[test]
    fn seeking_after_active_harmonic_voice_does_not_overflow_voice_pool() {
        let sr = 48_000.0;
        let len = (sr * 0.8) as usize;
        // Two consecutive voiced notes (220 Hz then 330 Hz) so seeking switches active blob IDs.
        let samples: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f32 / sr as f32;
                let f0 = if i < len / 2 { 220.0 } else { 330.0 };
                0.4 * (TAU * f0 * t).sin() + 0.15 * (TAU * f0 * 2.0 * t).sin()
            })
            .collect();

        let mut src = AudioSourceData::new(77, "seek_overflow".into(), sr, vec![samples]);
        let res = analyze_audio_source_full(
            &src,
            AnalysisConfig::for_algorithm(AlgorithmMode::Melodic),
            |_| {},
        );
        apply_analysis_result(&mut src, AlgorithmMode::Melodic, res);
        let doc = build_single_source_doc(src);

        let mut engine = RenderEngine::new(sr);
        engine.set_plan(doc.build_render_plan());
        engine.apply_command(AudioCommand::StandalonePlay);

        // Pitch center > 0 forces the harmonic voice pool (`acquire_voice_slot`) path.
        let settings = PitchCorrectionSettings::with_pitch_and_formant(1.0, 0.0);
        for i in 0..2048 {
            let _ = engine.render_sample(false, 0, i, 0, true, 0.0, settings, 1.0);
        }

        // Seek resets `last_timeline_sample = i64::MIN`; allocating a slot for the next blob must not overflow.
        engine.apply_command(AudioCommand::StandaloneSeek((len / 2 + 1024) as i64));
        let mut peak = 0.0_f32;
        for i in 0..2048 {
            peak = peak.max(
                engine
                    .render_sample(false, 0, i, 0, true, 0.0, settings, 1.0)
                    .abs(),
            );
        }
        assert!(peak > 0.05, "expected audio after seek, got peak={peak}");
    }

    #[test]
    fn adjacent_pitch_shifted_blobs_have_zero_boundary_clicks_or_residual_cliffs() {
        let sr = 48_000.0;
        let len = (sr * 0.9) as usize;
        // Continuous 3-note legato vocal phrase ("na-na-na") with no silence gaps between notes.
        let mut phase = 0.0_f64;
        let mut samples = Vec::with_capacity(len);
        for i in 0..len {
            let t = i as f64 / sr;
            let hz = if t < 0.3 {
                261.63
            } else if t < 0.6 {
                329.63
            } else {
                392.00
            };
            let env = (i as f32 / 600.0).min(1.0) * ((len - i) as f32 / 600.0).min(1.0);
            phase += std::f64::consts::TAU * hz / sr;
            let s = 0.45 * (phase as f32).sin()
                + 0.22 * (2.0 * phase as f32).sin()
                + 0.12 * (3.0 * phase as f32).sin();
            samples.push(s * env);
        }

        let orig_max_diff = samples
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max);

        let mut src = AudioSourceData::new(88, "legato_phrase".into(), sr, vec![samples]);
        let res = analyze_audio_source_full(
            &src,
            AnalysisConfig::for_algorithm(AlgorithmMode::Melodic),
            |_| {},
        );
        assert!(
            res.blobs.len() >= 3,
            "expected at least 3 legato blobs, got {}",
            res.blobs.len()
        );
        // Residual must NOT contain 1-sample cliff discontinuities at blob edges!
        let res_max_diff = res.residual[0]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            res_max_diff < orig_max_diff * 1.35 + 0.02,
            "residual has boundary click/cliff: res_max_diff={res_max_diff:.4} vs orig_max_diff={orig_max_diff:.4}"
        );

        apply_analysis_result(&mut src, AlgorithmMode::Melodic, res);
        let mut doc = build_single_source_doc(src);

        // Pitch-shift the middle note by +2 semitones while leaving neighbors unedited (worst-case transition!).
        let mid_blob_id = doc.sources[&88].detected_blobs[1].id;
        doc.modifications.get_mut(&88).unwrap().edits.insert(
            mid_blob_id,
            NoteBlobEdit {
                blob_id: mid_blob_id,
                pitch_offset_semitones: 2.0,
                fine_cents: 0.0,
                formant_shift_semitones: 0.0,
                time_offset_samples: 0,
                end_offset_samples: 0,
                gain_db: 0.0,
                muted: false,
            },
        );

        let rendered = render_document_mono(&doc, sr, len, 0.5, 0.0);
        let out_max_diff = rendered
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            out_max_diff < orig_max_diff * 1.8 + 0.03,
            "rendered legato transition has click/bip: out_max_diff={out_max_diff:.4} vs orig_max_diff={orig_max_diff:.4}"
        );
    }

    #[test]
    fn soft_separation_blends_transitions_while_hard_separation_stays_independent() {
        let tr = SoftTransition {
            neighbor_pitch_shift_st: 4.0,
            neighbor_formant_shift_st: 2.0,
            neighbor_gain_linear: 0.5,
            transition_samples: 1000.0,
        };
        // At the COLA boundary midpoint (`local_pos == half_win = 1024`), halfway between self (0,0,1.0) and neighbor (4,2,0.5).
        let (p_soft, f_soft, g_soft) =
            apply_soft_transitions(1024.0, 8000.0, 1024.0, Some(tr), None, 0.0, 0.0, 1.0);
        assert!((p_soft - 2.0).abs() < 1e-4);
        assert!((f_soft - 1.0).abs() < 1e-4);
        assert!((g_soft - 0.75).abs() < 1e-4);

        // Deep inside note: returns exact self values.
        let (p_mid, f_mid, g_mid) =
            apply_soft_transitions(4000.0, 8000.0, 1024.0, Some(tr), None, 0.0, 0.0, 1.0);
        assert!(p_mid.abs() < 1e-5);
        assert!(f_mid.abs() < 1e-5);
        assert!((g_mid - 1.0).abs() < 1e-5);

        // Across Hard separation (`None`): zero blending at boundary.
        let (p_hard, f_hard, g_hard) =
            apply_soft_transitions(1024.0, 8000.0, 1024.0, None, None, 0.0, 0.0, 1.0);
        assert!(p_hard.abs() < 1e-5);
        assert!(f_hard.abs() < 1e-5);
        assert!((g_hard - 1.0).abs() < 1e-5);
    }

    #[test]
    fn unedited_note_between_edited_soft_neighbors_has_zero_mid_note_phase_clicks() {
        let sr = 44_100.0;
        let seg = (sr * 0.30) as usize;
        let len = seg * 3;
        let mut samples = vec![0.0_f32; len];
        let mut phase = 0.0_f64;
        for (i, slot) in samples.iter_mut().enumerate() {
            let hz = if i < seg {
                220.0
            } else if i < seg * 2 {
                246.94 // B3
            } else {
                233.08 // A#3
            };
            phase += std::f64::consts::TAU * hz / sr;
            let env = (i as f32 / 300.0).min(1.0) * ((len - i) as f32 / 300.0).min(1.0);
            *slot = (0.55 * phase.sin() as f32 + 0.20 * (2.0 * phase).sin() as f32) * env;
        }
        let orig_max_diff = samples
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max);

        let mut src = AudioSourceData::new(99, "sandwich".into(), sr, vec![samples]);
        let res = analyze_audio_source_full(
            &src,
            AnalysisConfig::for_algorithm(AlgorithmMode::Melodic),
            |_| {},
        );
        apply_analysis_result(&mut src, AlgorithmMode::Melodic, res);
        assert!(src.detected_blobs.len() >= 3);
        let mut doc = build_single_source_doc(src);

        // Edit note 0 (+0.5 st) and note 2 (-0.5 st), leaving middle note 1 UNEDITED with pitch_center=0.0!
        let b0 = doc.sources[&99].detected_blobs[0].id;
        let b2 = doc.sources[&99].detected_blobs[2].id;
        let edits = &mut doc.modifications.get_mut(&99).unwrap().edits;
        edits.insert(
            b0,
            NoteBlobEdit {
                blob_id: b0,
                pitch_offset_semitones: 0.5,
                fine_cents: 0.0,
                formant_shift_semitones: 0.0,
                time_offset_samples: 0,
                end_offset_samples: 0,
                gain_db: 0.0,
                muted: false,
            },
        );
        edits.insert(
            b2,
            NoteBlobEdit {
                blob_id: b2,
                pitch_offset_semitones: -0.5,
                fine_cents: 0.0,
                formant_shift_semitones: 0.0,
                time_offset_samples: 0,
                end_offset_samples: 0,
                gain_db: 0.0,
                muted: false,
            },
        );

        let rendered = render_document_mono(&doc, sr, len, 0.0, 0.0);
        let out_max_diff = rendered
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            out_max_diff < orig_max_diff * 1.8 + 0.03,
            "mid-note click detected on unedited note between edited soft neighbors: out_max_diff={out_max_diff:.4} vs orig_max_diff={orig_max_diff:.4}"
        );
    }
}

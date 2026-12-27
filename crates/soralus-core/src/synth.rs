use crate::model::{RenderBlob, RenderPlan, RenderRegion};
use crate::shared::AudioCommand;
use std::f32::consts::TAU;
use std::sync::Arc;

/// Size of each Hann-windowed overlap-add grain used for duration-preserving pitch shifting.
const GRAIN_SAMPLES: usize = 1024;
const HALF_GRAIN: usize = GRAIN_SAMPLES / 2;

/// Short preview voice triggered when clicking or dragging a note blob in the editor.
struct AuditionVoice {
    channels: Arc<Vec<Vec<f32>>>,
    start_sample: usize,
    duration_samples: usize,
    cursor: usize,
    pitch_ratio: f32,
    gain: f32,
    source_sample_rate: f64,
}

/// Real-time lock-free audio renderer for Soralus (zero heap allocations in `process`).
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
    /// Precomputed Hann window table (`GRAIN_SAMPLES`) so `process()` does zero trig.
    hann: [f32; GRAIN_SAMPLES],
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
            hann,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        if sample_rate > 0.0 {
            self.sample_rate = sample_rate;
        }
    }

    pub fn set_plan(&mut self, plan: Arc<RenderPlan>) {
        self.plan = plan;
        if self.standalone_loop_end <= self.standalone_loop_start {
            self.standalone_loop_start = 0;
            self.standalone_loop_end =
                (self.plan.total_duration_seconds * self.sample_rate).round() as i64;
        }
    }

    pub fn apply_command(&mut self, cmd: AudioCommand) {
        match cmd {
            AudioCommand::StandalonePlay => {
                self.standalone_playing = true;
            }
            AudioCommand::StandaloneStop => {
                self.standalone_playing = false;
            }
            AudioCommand::StandaloneSeek(pos) => {
                self.standalone_position_samples = pos.max(0);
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
                source_sample_rate,
                start_sample,
                duration_samples,
                pitch_ratio,
                gain,
            } => {
                // Cap audition preview to ~0.45 s so dragging stays snappy.
                let max_preview = (self.sample_rate * 0.45) as usize;
                self.audition = Some(AuditionVoice {
                    channels,
                    start_sample,
                    duration_samples: duration_samples.min(max_preview).max(256),
                    cursor: 0,
                    pitch_ratio: pitch_ratio.clamp(0.25, 4.0),
                    gain,
                    source_sample_rate,
                });
            }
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

    /// Render a single frame (stereo/multi-channel) from the active regions at `timeline_sample`,
    /// returning `true` if any region contributed audio.
    fn sample_regions_at(
        &self,
        timeline_sample: i64,
        channel: usize,
        pitch_center: f32,
    ) -> (f32, bool) {
        let mut out = 0.0_f32;
        let mut active = false;
        let timeline_sec = timeline_sample as f64 / self.sample_rate;

        for reg in &self.plan.regions {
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
            let src_ch = &reg.channels[channel.min(reg.channels.len() - 1)];
            let rel_sec =
                (timeline_sec - r.start_in_playback_seconds) + r.start_in_modification_seconds;
            let src_pos = rel_sec * reg.source_sample_rate;
            out += self.sample_region_with_blobs(reg, src_ch, src_pos, pitch_center);
        }

        (out, active)
    }

    fn sample_region_with_blobs(
        &self,
        reg: &RenderRegion,
        src_ch: &[f32],
        src_pos: f64,
        pitch_center: f32,
    ) -> f32 {
        if src_ch.is_empty() || src_pos < 0.0 {
            return 0.0;
        }
        // Check whether this position falls inside a shifted or edited note blob.
        for blob in &reg.blobs {
            let shifted_start = blob.start_sample as i64 + blob.time_offset_samples;
            let shifted_end = shifted_start + blob.duration_samples as i64;
            let pos_i = src_pos.floor() as i64;
            if pos_i >= shifted_start && pos_i < shifted_end {
                let local_pos = src_pos - shifted_start as f64;
                let ratio = blob.pitch_ratio(pitch_center);
                let sample =
                    read_pitch_shifted_with_hann(&self.hann, src_ch, blob, local_pos, ratio);
                // Short 32-sample crossfade at blob boundaries to prevent clicks.
                let edge_fade = boundary_fade(local_pos, blob.duration_samples as f64, 32.0);
                return sample * blob.gain_linear * edge_fade;
            }
        }

        // Unvoiced / non-blob region: pass source audio verbatim via linear interpolation.
        lerp_sample(src_ch, src_pos)
    }

    /// Two-grain 50%-overlapped Hann OLA resampler preserving note duration while shifting pitch.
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
        let src_ch = &voice.channels[channel.min(voice.channels.len() - 1)];
        let sr_ratio = voice.source_sample_rate / self.sample_rate;
        let local = voice.cursor as f64 * sr_ratio;
        let pseudo_blob = RenderBlob {
            start_sample: voice.start_sample,
            duration_samples: voice.duration_samples,
            detected_midi: 69.0,
            pitch_offset_semitones: 0.0,
            fine_cents: 0.0,
            time_offset_samples: 0,
            gain_linear: voice.gain,
        };
        let s = read_pitch_shifted_with_hann(
            &self.hann,
            src_ch,
            &pseudo_blob,
            local,
            voice.pitch_ratio,
        );
        let env = boundary_fade(voice.cursor as f64, voice.duration_samples as f64, 256.0);
        let out = s * voice.gain * env;
        if advance {
            voice.cursor += 1;
            if voice.cursor >= voice.duration_samples {
                self.audition = None;
            }
        }
        out
    }

    /// Process an audio block.
    ///
    /// - When `daw_playing` is true and ARA regions exist, renders ARA regions at `daw_pos_samples`.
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
        pitch_center: f32,
        output_gain: f32,
    ) -> f32 {
        let has_regions = !self.plan.regions.is_empty();

        let (mut sample, rendered_region) = if daw_playing && has_regions {
            self.sample_regions_at(daw_sample_pos + frame_offset as i64, channel, pitch_center)
        } else if self.standalone_playing && has_regions {
            let pos = self.standalone_position_samples;
            self.sample_regions_at(pos, channel, pitch_center)
        } else {
            (0.0, false)
        };

        if !rendered_region {
            // Pass-through when unattached or outside ARA regions.
            sample = input_sample;
        }

        // Mix audition preview (only advance cursor once per stereo/multi-channel frame).
        sample += self.sample_audition(channel, is_last_channel);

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
                } else {
                    self.standalone_playing = false;
                    self.standalone_position_samples = 0;
                }
            }
        }

        (sample * output_gain).clamp(-4.0, 4.0)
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

#[inline]
fn boundary_fade(pos: f64, len: f64, ramp: f64) -> f32 {
    let r = ramp.min(len * 0.25).max(1.0);
    let fade_in = (pos / r).clamp(0.0, 1.0);
    let fade_out = ((len - pos) / r).clamp(0.0, 1.0);
    (fade_in.min(fade_out)) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AudioModificationData, AudioSourceData, PlaybackRegionData, SoralusDocument,
    };
    use std::collections::BTreeMap;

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
            time_offset_samples: 0,
            gain_db: 0.0,
            rms_level: 0.5,
            pitch_contour: vec![69.0; 16],
        });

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
                start_in_playback_seconds: 0.0,
                duration_in_playback_seconds: len as f64 / sr,
                start_in_modification_seconds: 0.0,
            },
        );

        let mut engine = RenderEngine::new(sr);
        engine.set_plan(doc.build_render_plan());
        engine.apply_command(AudioCommand::StandalonePlay);

        let mut peak = 0.0_f32;
        for i in 0..1024 {
            let s = engine.render_sample(false, 0, i, 0, true, 0.0, 0.0, 1.0);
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

        // Outside the DAW region (t = 0.0s), input passes through unchanged.
        let pass = engine.render_sample(true, 0, 0, 0, true, 0.25, 0.0, 1.0);
        assert!((pass - 0.25).abs() < 1e-6);

        // Inside the DAW region (t = 1.0s => sample 48000), region audio overrides silence input.
        let mut daw_peak = 0.0_f32;
        for i in 0..512 {
            let s = engine.render_sample(true, 48_000, i, 0, true, 0.0, 0.0, 1.0);
            daw_peak = daw_peak.max(s.abs());
        }
        assert!(
            daw_peak > 0.1,
            "expected DAW region playback, got {daw_peak}"
        );

        // Trigger audition preview while stopped and verify audible output + auto-finish.
        engine.apply_command(AudioCommand::AuditionBlob {
            channels: Arc::new(vec![samples]),
            source_sample_rate: sr,
            start_sample: 0,
            duration_samples: 512,
            pitch_ratio: 1.25,
            gain: 1.0,
        });
        let mut aud_peak = 0.0_f32;
        for i in 0..512 {
            let s = engine.render_sample(false, 0, i, 0, true, 0.0, 0.0, 1.0);
            aud_peak = aud_peak.max(s.abs());
        }
        assert!(
            aud_peak > 0.05,
            "expected audible audition preview, got {aud_peak}"
        );
        // After audition ends, silence input returns zero.
        let post = engine.render_sample(false, 0, 0, 0, true, 0.0, 0.0, 1.0);
        assert!(post.abs() < 1e-6);
    }

    #[test]
    fn one_shot_standalone_stops_at_end_of_timeline() {
        let sr = 48_000.0;
        let len = 480; // 10ms
        let src = AudioSourceData::new(1, "short".into(), sr, vec![vec![0.2; len]]);
        let mut doc = SoralusDocument::default();
        doc.sources.insert(1, src);
        doc.modifications.insert(
            1,
            AudioModificationData {
                id: 1,
                source_id: 1,
                name: "m".into(),
                edits: BTreeMap::new(),
            },
        );
        doc.regions.insert(
            1,
            PlaybackRegionData {
                id: 1,
                modification_id: 1,
                start_in_playback_seconds: 0.0,
                duration_in_playback_seconds: len as f64 / sr,
                start_in_modification_seconds: 0.0,
            },
        );

        let mut engine = RenderEngine::new(sr);
        engine.set_plan(doc.build_render_plan());
        engine.apply_command(AudioCommand::StandaloneSetLoop {
            enabled: false,
            start_samples: 0,
            end_samples: len as i64,
        });
        engine.apply_command(AudioCommand::StandalonePlay);
        for i in 0..len + 10 {
            let _ = engine.render_sample(false, 0, i, 0, true, 0.0, 0.0, 1.0);
        }
        assert!(!engine.standalone_playing());
        assert_eq!(engine.standalone_position_samples(), 0);
    }
}

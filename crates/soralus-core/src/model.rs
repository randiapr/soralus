use crate::dsp::{ENVELOPE_BINS, MAX_HARMONICS};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Stable identifier for an audio source (host ARA source or standalone file).
pub type AudioSourceId = u64;
/// Stable identifier for an audio modification (owns note edits on top of a source).
pub type AudioModificationId = u64;
/// Stable identifier for a playback region placed on the timeline.
pub type PlaybackRegionId = u64;
/// Stable identifier for an individual detected note blob.
pub type NoteBlobId = u64;

/// Progress of non-realtime pitch & note-blob analysis on an audio source.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AnalysisStatus {
    #[default]
    Pending,
    Analyzing(f32),
    Ready,
}

/// Core Soralus vocal deconstruction & resynthesis algorithm mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlgorithmMode {
    /// Monophonic lead vocals: harmonic/sibilance separation, vocal overtone & formant
    /// modeling, and perceptually weighted musical pitch center.
    #[default]
    Melodic,
    /// Rhythmic vocals, rap cadences, beatboxing & vocal chops: spectral-flux + HFC onset
    /// slicing preserving sharp vocal consonant/breath transients.
    Percussive,
    /// Polyphonic vocal harmonies, stacked backing vocals & choir stems: Direct Note Access (DNA)
    /// multi-F0 separation and shared-overtone partitioning for per-voice vocal editing.
    PolyphonicDna,
}

impl AlgorithmMode {
    /// Short display label for compact DAW toolbars.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Melodic => "Lead",
            Self::Percussive => "Rhythm",
            Self::PolyphonicDna => "DNA",
        }
    }
}

/// Classification of an individual [`NoteBlob`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobKind {
    #[default]
    Melodic,
    Polyphonic,
    Percussive,
}

/// Vocal pitch-detector input type setting the listening frequency range so Soralus avoids
/// octave overtone glitches and low room rumble.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VocalInputType {
    /// Full vocal tessitura (`75 Hz .. 1150 Hz`, D#2–D6) for general singing voices.
    #[default]
    Voice,
    /// Alto & Tenor range (`100 Hz .. 900 Hz`, G2–A5).
    AltoTenor,
    /// Soprano & high lead vocals (`165 Hz .. 1250 Hz`, E3–D#6) — rejects low room rumble.
    Soprano,
    /// Low Male / Bass-Baritone (`65 Hz .. 520 Hz`, C2–C5) — rejects high octave glitches.
    LowMale,
}

impl VocalInputType {
    /// Listening `(min_hz, max_hz)` bounds for pitch and DNA analysis.
    #[must_use]
    pub const fn frequency_range_hz(self) -> (f32, f32) {
        match self {
            Self::Voice => (75.0, 1150.0),
            Self::AltoTenor => (100.0, 900.0),
            Self::Soprano => (165.0, 1250.0),
            Self::LowMale => (65.0, 520.0),
        }
    }

    /// Display label for DAW toolbars and selectors.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Voice => "Voice",
            Self::AltoTenor => "Alto-Tenor",
            Self::Soprano => "Soprano",
            Self::LowMale => "Low Male",
        }
    }
}

/// Real-time vocal pitch-correction knob state consumed lock-free by [`crate::RenderEngine`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PitchCorrectionSettings {
    /// Global pitch-center correction amount (`0.0..=1.0`, `0%..=100%`).
    pub pitch_center: f32,
    /// Retune Speed in milliseconds (`0.0..=400.0` ms): `0–15 ms` hard-tune, `20–50 ms` pop/R&B, `60–150+ ms` natural.
    pub retune_speed_ms: f32,
    /// Humanize (`0.0..=1.0`, `0%..=100%`): fast pitch landing on onset, slower tracking on sustain.
    pub humanize: f32,
    /// Flex-Tune / Natural Vibrato (`0.0..=1.0`, `0%..=100%`): lets natural vibrato & bends swing above/below target.
    pub flex_tune: f32,
    /// Global Formant (Throat Length) shift in semitones (`-12.0..=+12.0`).
    pub formant_shift_semitones: f32,
}

impl Default for PitchCorrectionSettings {
    fn default() -> Self {
        Self {
            pitch_center: 0.0,
            retune_speed_ms: 40.0,
            humanize: 0.35,
            flex_tune: 0.25,
            formant_shift_semitones: 0.0,
        }
    }
}

impl PitchCorrectionSettings {
    /// Convenience constructor setting pitch center and global formant shift with musical defaults.
    #[must_use]
    pub fn with_pitch_and_formant(pitch_center: f32, formant_shift_semitones: f32) -> Self {
        Self {
            pitch_center: pitch_center.clamp(0.0, 1.0),
            formant_shift_semitones: formant_shift_semitones.clamp(-12.0, 12.0),
            ..Self::default()
        }
    }
}

/// Active manipulation tool in the piano-roll editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditTool {
    #[default]
    Pitch,
    Timing,
    Gain,
    Formant,
    /// Note Separation Tool: insert, move, and remove note separations.
    NoteSeparation,
    /// Separation Type Tool (sub-tool): toggle separations between soft and hard.
    SeparationType,
}

/// Type of boundary separating two consecutive notes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeparationKind {
    /// Linked consecutive notes: moving the end of the first note moves the start of the
    /// second with no gap, and pitch, formant, and amplitude transitions cross the boundary.
    Soft,
    /// Independent consecutive notes: no timing link and no pitch/formant/amplitude transitions.
    #[default]
    Hard,
}

/// Separation boundary between two consecutive note blobs on the same source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteSeparation {
    /// Preceding note blob ID.
    pub left_blob_id: NoteBlobId,
    /// Following note blob ID.
    pub right_blob_id: NoteBlobId,
    /// Current separation type (`Soft` or `Hard`).
    pub kind: SeparationKind,
    /// True if this separation may be converted to `Soft` (originally soft, or Percussive material).
    pub can_be_soft: bool,
}

/// Fixed-size lock-free neighbor transition descriptor for soft-separated blobs in [`RenderBlob`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoftTransition {
    /// Neighbor note's manual pitch shift in semitones.
    pub neighbor_pitch_shift_st: f32,
    /// Neighbor note's formant shift in semitones.
    pub neighbor_formant_shift_st: f32,
    /// Neighbor note's linear gain.
    pub neighbor_gain_linear: f32,
    /// Half-width of the raised-cosine transition zone in source samples.
    pub transition_samples: f32,
}

/// Detected unpitched vocal / sibilant span ("S", "SH", "T", "K", plosives, breaths)
/// kept unshifted in the residual bed.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SibilanceSpan {
    pub start_sample: usize,
    pub duration_samples: usize,
    /// Normalized sibilance intensity (`0.0..=1.0`).
    pub intensity: f32,
}

/// Per-frame harmonic overtone & formant spectral-envelope model for one note blob.
#[derive(Clone, Debug, PartialEq)]
pub struct HarmonicFrame {
    /// Instantaneous fundamental frequency in Hz.
    pub f0_hz: f32,
    /// Voiced harmonic weight (`0.0..=1.0`, fading to `0.0` during unpitched consonants).
    pub voiced_weight: f32,
    /// Stereo pan estimate (`-1.0` = hard left, `0.0` = center, `+1.0` = hard right).
    pub pan: f32,
    /// Linear amplitudes of harmonics `k = 1..=MAX_HARMONICS`.
    pub amplitudes: [f32; MAX_HARMONICS],
    /// Zero-phase center phases (radians) of harmonics `k = 1..=MAX_HARMONICS`.
    pub phases: [f32; MAX_HARMONICS],
    /// Smooth 32-bin log-frequency spectral/formant envelope (`60 Hz..=16 kHz`).
    pub envelope: [f32; ENVELOPE_BINS],
}

impl Default for HarmonicFrame {
    fn default() -> Self {
        Self {
            f0_hz: 0.0,
            voiced_weight: 0.0,
            pan: 0.0,
            amplitudes: [0.0; MAX_HARMONICS],
            phases: [0.0; MAX_HARMONICS],
            envelope: [1e-6; ENVELOPE_BINS],
        }
    }
}

/// Immutable per-blob harmonic partial & formant model shared via `Arc` with the RT renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct HarmonicTrack {
    pub hop_size: usize,
    pub window_size: usize,
    pub sample_rate: f32,
    /// Frame-by-frame harmonic overtones and formant envelopes covering the blob.
    pub frames: Vec<HarmonicFrame>,
    /// Exact unedited per-channel harmonic waveform extracted for bit-transparent identity playback
    /// (`residual + sum_n orig_harmonic_channels == source`).
    pub orig_harmonic_channels: Vec<Vec<f32>>,
}

/// Tempo point synced from an ARA 2 `MusicalContext` or standalone tempo bar.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempoPoint {
    /// Timeline time in seconds from project origin.
    pub time_seconds: f64,
    /// Musical position in quarter-note beats.
    pub quarter_position: f64,
    /// Tempo in beats per minute at this point.
    pub bpm: f64,
}

/// Time signature entry synced from an ARA 2 `MusicalContext` or standalone meter.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimeSignaturePoint {
    pub quarter_position: f64,
    pub numerator: u32,
    pub denominator: u32,
}

/// Piecewise-constant tempo and meter map converting between seconds/samples and beats.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempoMap {
    pub tempo_points: Vec<TempoPoint>,
    pub time_signatures: Vec<TimeSignaturePoint>,
}

impl Default for TempoMap {
    fn default() -> Self {
        Self {
            tempo_points: vec![TempoPoint {
                time_seconds: 0.0,
                quarter_position: 0.0,
                bpm: 120.0,
            }],
            time_signatures: vec![TimeSignaturePoint {
                quarter_position: 0.0,
                numerator: 4,
                denominator: 4,
            }],
        }
    }
}

impl TempoMap {
    /// Ensure at least one valid tempo point and time signature exist, sorted by position.
    pub fn normalize(&mut self) {
        self.tempo_points
            .retain(|p| p.bpm.is_finite() && p.bpm > 1.0);
        self.tempo_points.sort_by(|a, b| {
            a.time_seconds
                .partial_cmp(&b.time_seconds)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if self.tempo_points.is_empty() {
            self.tempo_points.push(TempoPoint {
                time_seconds: 0.0,
                quarter_position: 0.0,
                bpm: 120.0,
            });
        }
        self.time_signatures
            .retain(|ts| ts.numerator > 0 && ts.denominator > 0);
        self.time_signatures.sort_by(|a, b| {
            a.quarter_position
                .partial_cmp(&b.quarter_position)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if self.time_signatures.is_empty() {
            self.time_signatures.push(TimeSignaturePoint {
                quarter_position: 0.0,
                numerator: 4,
                denominator: 4,
            });
        }
    }

    /// Return the primary BPM at `time_seconds`.
    #[must_use]
    pub fn bpm_at_seconds(&self, time_seconds: f64) -> f64 {
        let mut bpm = self
            .tempo_points
            .first()
            .map_or(120.0, |p| p.bpm.clamp(20.0, 400.0));
        for pt in &self.tempo_points {
            if pt.time_seconds <= time_seconds {
                bpm = pt.bpm.clamp(20.0, 400.0);
            } else {
                break;
            }
        }
        bpm
    }

    /// Primary time signature at `quarter_position`.
    #[must_use]
    pub fn time_signature_at_beat(&self, quarter_position: f64) -> (u32, u32) {
        let mut sig = self
            .time_signatures
            .first()
            .map_or((4, 4), |ts| (ts.numerator, ts.denominator));
        for ts in &self.time_signatures {
            if ts.quarter_position <= quarter_position {
                sig = (ts.numerator, ts.denominator);
            } else {
                break;
            }
        }
        sig
    }

    /// Convert timeline seconds to quarter-note beats.
    #[must_use]
    pub fn seconds_to_beats(&self, seconds: f64) -> f64 {
        let Some(first) = self.tempo_points.first() else {
            return seconds * 2.0;
        };
        if seconds <= first.time_seconds {
            let dt = seconds - first.time_seconds;
            return first.quarter_position + dt * (first.bpm / 60.0);
        }
        let mut active = first;
        for pt in &self.tempo_points[1..] {
            if pt.time_seconds <= seconds {
                active = pt;
            } else {
                break;
            }
        }
        active.quarter_position + (seconds - active.time_seconds) * (active.bpm / 60.0)
    }

    /// Convert quarter-note beats to timeline seconds.
    #[must_use]
    pub fn beats_to_seconds(&self, beats: f64) -> f64 {
        let Some(first) = self.tempo_points.first() else {
            return beats * 0.5;
        };
        if beats <= first.quarter_position {
            let db = beats - first.quarter_position;
            return first.time_seconds + db * (60.0 / first.bpm);
        }
        let mut active = first;
        for pt in &self.tempo_points[1..] {
            if pt.quarter_position <= beats {
                active = pt;
            } else {
                break;
            }
        }
        active.time_seconds + (beats - active.quarter_position) * (60.0 / active.bpm)
    }

    /// Convert sample index at `sample_rate` to quarter-note beats.
    #[must_use]
    pub fn samples_to_beats(&self, samples: f64, sample_rate: f64) -> f64 {
        if sample_rate <= 0.0 {
            return 0.0;
        }
        self.seconds_to_beats(samples / sample_rate)
    }

    /// Convert quarter-note beats to sample index at `sample_rate`.
    #[must_use]
    pub fn beats_to_samples(&self, beats: f64, sample_rate: f64) -> f64 {
        self.beats_to_seconds(beats) * sample_rate
    }
}

/// Raw audio source data pulled via ARA 2 `HostAudioReader` or loaded from a local file.
#[derive(Clone, Debug)]
pub struct AudioSourceData {
    pub id: AudioSourceId,
    pub name: String,
    pub sample_rate: f64,
    /// Planar channel buffers (`channels[ch][sample]`), wrapped in `Arc` for zero-copy RT sharing.
    pub channels: Arc<Vec<Vec<f32>>>,
    /// Exact unpitched / sibilant / noise residual (`orig - sum_n orig_harmonics`), kept at natural pitch.
    pub residual: Arc<Vec<Vec<f32>>>,
    /// Active deconstruction algorithm applied to this audio source.
    pub algorithm: AlgorithmMode,
    /// Vocal input type frequency range used during pitch/DNA detection.
    pub input_type: VocalInputType,
    /// Downsampled min/max peak pairs (256 samples per bucket) for fast waveform rendering.
    pub peak_cache: Arc<Vec<(f32, f32)>>,
    pub analysis_status: AnalysisStatus,
    /// Base detected note blobs from pitch/DNA/onset analysis on this source.
    pub detected_blobs: Vec<NoteBlob>,
    /// Note separation boundaries (soft/hard) linking consecutive blobs on this source.
    pub separations: Vec<NoteSeparation>,
    /// Monotonic blob ID allocator for split operations.
    pub next_blob_id: NoteBlobId,
    /// Detected sibilance/unpitched regions ("S", "T", "K", breaths) for UI visualization.
    pub sibilance_regions: Vec<SibilanceSpan>,
}

impl AudioSourceData {
    /// Peak bucket size in samples.
    pub const PEAK_BUCKET_SAMPLES: usize = 256;

    /// Build a new `AudioSourceData` and compute its waveform peak cache.
    #[must_use]
    pub fn new(id: AudioSourceId, name: String, sample_rate: f64, channels: Vec<Vec<f32>>) -> Self {
        let peaks = Self::compute_peaks(&channels);
        let shared_channels = Arc::new(channels);
        Self {
            id,
            name,
            sample_rate: if sample_rate > 0.0 {
                sample_rate
            } else {
                44100.0
            },
            residual: Arc::clone(&shared_channels),
            channels: shared_channels,
            algorithm: AlgorithmMode::default(),
            input_type: VocalInputType::default(),
            peak_cache: Arc::new(peaks),
            analysis_status: AnalysisStatus::Pending,
            detected_blobs: Vec::new(),
            separations: Vec::new(),
            next_blob_id: 1,
            sibilance_regions: Vec::new(),
        }
    }

    /// Number of samples in the longest channel.
    #[must_use]
    pub fn num_samples(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    /// Number of audio channels.
    #[must_use]
    pub fn num_channels(&self) -> usize {
        self.channels.len()
    }

    /// Duration in seconds.
    #[must_use]
    pub fn duration_seconds(&self) -> f64 {
        self.num_samples() as f64 / self.sample_rate
    }

    #[must_use]
    fn compute_peaks(channels: &[Vec<f32>]) -> Vec<(f32, f32)> {
        let len = channels.first().map_or(0, Vec::len);
        if len == 0 {
            return Vec::new();
        }
        let buckets = len.div_ceil(Self::PEAK_BUCKET_SAMPLES);
        let mut peaks = Vec::with_capacity(buckets);
        for b in 0..buckets {
            let start = b * Self::PEAK_BUCKET_SAMPLES;
            let end = (start + Self::PEAK_BUCKET_SAMPLES).min(len);
            let mut min_v = 0.0_f32;
            let mut max_v = 0.0_f32;
            for i in start..end {
                let mut sum = 0.0_f32;
                for ch in channels {
                    sum += ch.get(i).copied().unwrap_or(0.0);
                }
                let mono = sum / channels.len().max(1) as f32;
                if mono < min_v {
                    min_v = mono;
                }
                if mono > max_v {
                    max_v = mono;
                }
            }
            peaks.push((min_v, max_v));
        }
        peaks
    }
}

/// Individual detected & editable note blob on the piano roll.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoteBlob {
    pub id: NoteBlobId,
    pub source_id: AudioSourceId,
    /// Original onset in samples relative to the audio source start.
    pub start_sample: usize,
    /// Original duration in samples.
    pub duration_samples: usize,
    /// Detected perceptual musical pitch center in fractional MIDI note units (A4 = 69.0).
    pub detected_midi: f32,
    /// User pitch shift in semitones (can be fractional or integer).
    pub pitch_offset_semitones: f32,
    /// Fine pitch offset in cents (`-100.0..=100.0`).
    pub fine_cents: f32,
    /// Per-blob formant shift in semitones (`-12.0..=+12.0`).
    #[serde(default)]
    pub formant_shift_semitones: f32,
    /// User horizontal timing shift in samples relative to `start_sample`.
    pub time_offset_samples: i64,
    /// User horizontal end-edge timing shift in samples relative to original note end.
    #[serde(default)]
    pub end_offset_samples: i64,
    /// Per-blob level trim in decibels (`-24.0..=+12.0`).
    pub gain_db: f32,
    /// True if this individual vocal note blob is muted (ideal for isolating singers in Vocal DNA mode).
    #[serde(default)]
    pub muted: bool,
    /// Normalized peak RMS envelope (`0.0..=1.0`) used to scale visual blob thickness.
    pub rms_level: f32,
    /// Average sibilance / unpitched energy ratio (`0.0..=1.0`) across this note.
    #[serde(default)]
    pub sibilance_ratio: f32,
    /// Blob algorithm classification (`Melodic`, `Polyphonic`, or `Percussive`).
    #[serde(default)]
    pub kind: BlobKind,
    /// Frame-by-frame fractional MIDI pitch curve inside this note blob.
    pub pitch_contour: Vec<f32>,
    /// Extracted harmonic partial & formant envelope model for true harmonic resynthesis.
    #[serde(skip)]
    pub harmonic_track: Option<Arc<HarmonicTrack>>,
}

impl NoteBlob {
    /// Effective MIDI pitch after user shift and fine-tuning.
    #[must_use]
    pub fn effective_midi(&self) -> f32 {
        self.detected_midi + self.pitch_offset_semitones + self.fine_cents / 100.0
    }

    /// Effective pitch ratio (`2^(delta_semitones / 12)`) given a global pitch-center strength (`0..=1`).
    #[must_use]
    pub fn pitch_ratio(&self, global_pitch_center: f32) -> f32 {
        let center_correction =
            (self.detected_midi.round() - self.detected_midi) * global_pitch_center;
        let total_semitones =
            self.pitch_offset_semitones + self.fine_cents / 100.0 + center_correction;
        2.0_f32.powf(total_semitones / 12.0)
    }

    /// Effective formant shift ratio combining per-blob and global DAW-automatable formant shift.
    #[must_use]
    pub fn formant_ratio(&self, global_formant_shift: f32) -> f32 {
        let total = (self.formant_shift_semitones + global_formant_shift).clamp(-24.0, 24.0);
        2.0_f32.powf(total / 12.0)
    }

    /// Musical/visual start sample of this blob (excludes leading COLA taper for harmonic tracks
    /// so consecutive separated notes meet cleanly edge-to-edge).
    #[must_use]
    pub fn logical_start_sample(&self) -> usize {
        if let Some(track) = self.harmonic_track.as_ref() {
            let half_win = track.window_size / 2;
            (self.start_sample + half_win).min(self.start_sample + self.duration_samples)
        } else {
            self.start_sample
        }
    }

    /// Musical/visual end sample of this blob (excludes trailing COLA taper for harmonic tracks
    /// so consecutive separated notes meet cleanly edge-to-edge).
    #[must_use]
    pub fn logical_end_sample(&self) -> usize {
        if let Some(track) = self.harmonic_track.as_ref() {
            let half_win = track.window_size / 2;
            let span = track.frames.len() * track.hop_size;
            (self.start_sample + half_win + span)
                .min(self.start_sample + self.duration_samples)
                .max(self.logical_start_sample())
        } else {
            self.start_sample + self.duration_samples
        }
    }

    /// Effective musical/visual start sample including user timing shift.
    #[must_use]
    pub fn effective_logical_start_sample(&self) -> i64 {
        self.logical_start_sample() as i64 + self.time_offset_samples
    }

    /// Effective musical/visual end sample including user end-edge timing shift.
    #[must_use]
    pub fn effective_logical_end_sample(&self) -> i64 {
        let min_end = self.effective_logical_start_sample() + 256;
        (self.logical_end_sample() as i64 + self.end_offset_samples).max(min_end)
    }

    /// True if the user has modified pitch, formant, timing, gain, or mute away from defaults.
    #[must_use]
    pub fn is_edited(&self) -> bool {
        self.pitch_offset_semitones.abs() > 1e-4
            || self.fine_cents.abs() > 1e-3
            || self.formant_shift_semitones.abs() > 1e-4
            || self.time_offset_samples != 0
            || self.end_offset_samples != 0
            || self.gain_db.abs() > 1e-3
            || self.muted
    }

    /// Snap this blob's pitch directly to the nearest exact semitone (zeroing drift).
    pub fn snap_to_nearest_semitone(&mut self) {
        let target = self.effective_midi().round();
        self.pitch_offset_semitones = target - self.detected_midi;
        self.fine_cents = 0.0;
    }

    /// Reset all user edits back to the original detected note.
    pub fn reset_edits(&mut self) {
        self.pitch_offset_semitones = 0.0;
        self.fine_cents = 0.0;
        self.formant_shift_semitones = 0.0;
        self.time_offset_samples = 0;
        self.end_offset_samples = 0;
        self.gain_db = 0.0;
        self.muted = false;
    }

    /// Build a [`NoteBlobEdit`] capturing this blob's current edit fields.
    #[must_use]
    pub const fn to_edit(&self) -> NoteBlobEdit {
        NoteBlobEdit {
            blob_id: self.id,
            pitch_offset_semitones: self.pitch_offset_semitones,
            fine_cents: self.fine_cents,
            formant_shift_semitones: self.formant_shift_semitones,
            time_offset_samples: self.time_offset_samples,
            end_offset_samples: self.end_offset_samples,
            gain_db: self.gain_db,
            muted: self.muted,
        }
    }
}

/// Serializable delta for persisting note-blob edits in DAW/ARA archives and presets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoteBlobEdit {
    pub blob_id: NoteBlobId,
    pub pitch_offset_semitones: f32,
    pub fine_cents: f32,
    #[serde(default)]
    pub formant_shift_semitones: f32,
    pub time_offset_samples: i64,
    #[serde(default)]
    pub end_offset_samples: i64,
    pub gain_db: f32,
    #[serde(default)]
    pub muted: bool,
}

/// Per-modification edit container (maps onto ARA `AudioModification`).
#[derive(Clone, Debug)]
pub struct AudioModificationData {
    pub id: AudioModificationId,
    pub source_id: AudioSourceId,
    pub name: String,
    /// Per-blob edits keyed by `NoteBlobId`.
    pub edits: BTreeMap<NoteBlobId, NoteBlobEdit>,
}

/// Timeline placement of an `AudioModification` (maps onto ARA `PlaybackRegion`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaybackRegionData {
    pub id: PlaybackRegionId,
    pub modification_id: AudioModificationId,
    /// Start position on the project timeline in seconds.
    pub start_in_playback_seconds: f64,
    /// Duration on the project timeline in seconds.
    pub duration_in_playback_seconds: f64,
    /// Offset into the audio modification/source in seconds.
    pub start_in_modification_seconds: f64,
}

/// Summary of ARA 2 role flags assigned by the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AraRoleSummary {
    pub playback_renderer: bool,
    pub editor_renderer: bool,
    pub editor_view: bool,
}

/// Diagnostic snapshot shown in the UI ARA HUD.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AraStatusSnapshot {
    pub connected: bool,
    pub document_name: String,
    pub roles: AraRoleSummary,
    pub source_count: usize,
    pub region_count: usize,
    pub analysis_progress: f32,
}

/// Complete mutable document graph owned behind `RwLock` on the model/UI thread.
#[derive(Clone, Debug, Default)]
pub struct SoralusDocument {
    pub name: String,
    pub tempo_map: TempoMap,
    pub sources: BTreeMap<AudioSourceId, AudioSourceData>,
    pub modifications: BTreeMap<AudioModificationId, AudioModificationData>,
    pub regions: BTreeMap<PlaybackRegionId, PlaybackRegionData>,
}

impl SoralusDocument {
    /// Materialize the effective note blobs for a given modification (applying its edits).
    #[must_use]
    pub fn effective_blobs_for_modification(&self, mod_id: AudioModificationId) -> Vec<NoteBlob> {
        let Some(modification) = self.modifications.get(&mod_id) else {
            return Vec::new();
        };
        let Some(source) = self.sources.get(&modification.source_id) else {
            return Vec::new();
        };
        source
            .detected_blobs
            .iter()
            .map(|base| {
                let mut blob = base.clone();
                if let Some(edit) = modification.edits.get(&blob.id) {
                    blob.pitch_offset_semitones = edit.pitch_offset_semitones;
                    blob.fine_cents = edit.fine_cents;
                    blob.formant_shift_semitones = edit.formant_shift_semitones;
                    blob.time_offset_samples = edit.time_offset_samples;
                    blob.end_offset_samples = edit.end_offset_samples;
                    blob.gain_db = edit.gain_db;
                    blob.muted = edit.muted;
                }
                blob
            })
            .collect()
    }

    /// Total timeline length in seconds across all playback regions.
    #[must_use]
    pub fn total_duration_seconds(&self) -> f64 {
        self.regions
            .values()
            .map(|r| r.start_in_playback_seconds + r.duration_in_playback_seconds)
            .fold(0.0_f64, f64::max)
    }

    /// Build an immutable, lock-free `RenderPlan` snapshot for the audio thread.
    #[must_use]
    pub fn build_render_plan(&self) -> Arc<RenderPlan> {
        let mut render_regions = Vec::with_capacity(self.regions.len());
        for region in self.regions.values() {
            let Some(modification) = self.modifications.get(&region.modification_id) else {
                continue;
            };
            let Some(source) = self.sources.get(&modification.source_id) else {
                continue;
            };
            let eff_blobs = self.effective_blobs_for_modification(modification.id);
            let blob_by_id: BTreeMap<NoteBlobId, usize> = eff_blobs
                .iter()
                .enumerate()
                .map(|(idx, b)| (b.id, idx))
                .collect();
            let mut soft_prev_map: BTreeMap<NoteBlobId, SoftTransition> = BTreeMap::new();
            let mut soft_next_map: BTreeMap<NoteBlobId, SoftTransition> = BTreeMap::new();
            let max_trans_samples = (source.sample_rate * 0.035) as f32;
            for sep in &source.separations {
                if sep.kind != SeparationKind::Soft {
                    continue;
                }
                let (Some(&li), Some(&ri)) = (
                    blob_by_id.get(&sep.left_blob_id),
                    blob_by_id.get(&sep.right_blob_id),
                ) else {
                    continue;
                };
                let left = &eff_blobs[li];
                let right = &eff_blobs[ri];
                if left.muted || right.muted {
                    continue;
                }
                let left_dur = left.duration_samples as f32;
                let right_dur = right.duration_samples as f32;
                let trans = max_trans_samples
                    .min(left_dur * 0.25)
                    .min(right_dur * 0.25)
                    .max(64.0);
                soft_next_map.insert(
                    left.id,
                    SoftTransition {
                        neighbor_pitch_shift_st: right.pitch_offset_semitones
                            + right.fine_cents / 100.0,
                        neighbor_formant_shift_st: right.formant_shift_semitones,
                        neighbor_gain_linear: 10.0_f32.powf(right.gain_db / 20.0),
                        transition_samples: trans,
                    },
                );
                soft_prev_map.insert(
                    right.id,
                    SoftTransition {
                        neighbor_pitch_shift_st: left.pitch_offset_semitones
                            + left.fine_cents / 100.0,
                        neighbor_formant_shift_st: left.formant_shift_semitones,
                        neighbor_gain_linear: 10.0_f32.powf(left.gain_db / 20.0),
                        transition_samples: trans,
                    },
                );
            }

            let blobs = eff_blobs
                .into_iter()
                .map(|b| RenderBlob {
                    id: b.id,
                    start_sample: b.start_sample,
                    duration_samples: b.duration_samples,
                    detected_midi: b.detected_midi,
                    pitch_offset_semitones: b.pitch_offset_semitones,
                    fine_cents: b.fine_cents,
                    formant_shift_semitones: b.formant_shift_semitones,
                    time_offset_samples: b.time_offset_samples,
                    end_offset_samples: b.end_offset_samples,
                    gain_linear: 10.0_f32.powf(b.gain_db / 20.0),
                    muted: b.muted,
                    kind: b.kind,
                    soft_prev: soft_prev_map.get(&b.id).copied(),
                    soft_next: soft_next_map.get(&b.id).copied(),
                    harmonic_track: b.harmonic_track,
                })
                .collect();
            render_regions.push(RenderRegion {
                region: *region,
                algorithm: source.algorithm,
                source_sample_rate: source.sample_rate,
                channels: Arc::clone(&source.channels),
                residual: Arc::clone(&source.residual),
                blobs,
            });
        }
        Arc::new(RenderPlan {
            regions: render_regions,
            total_duration_seconds: self.total_duration_seconds(),
        })
    }
}

/// Compact RT-safe blob descriptor inside [`RenderPlan`].
#[derive(Clone, Debug)]
pub struct RenderBlob {
    pub id: NoteBlobId,
    pub start_sample: usize,
    pub duration_samples: usize,
    pub detected_midi: f32,
    pub pitch_offset_semitones: f32,
    pub fine_cents: f32,
    pub formant_shift_semitones: f32,
    pub time_offset_samples: i64,
    pub end_offset_samples: i64,
    pub gain_linear: f32,
    pub muted: bool,
    pub kind: BlobKind,
    pub soft_prev: Option<SoftTransition>,
    pub soft_next: Option<SoftTransition>,
    pub harmonic_track: Option<Arc<HarmonicTrack>>,
}

impl RenderBlob {
    /// Effective pitch ratio given global pitch-center strength (`0..=1`).
    #[must_use]
    pub fn pitch_ratio(&self, global_pitch_center: f32) -> f32 {
        let center_correction =
            (self.detected_midi.round() - self.detected_midi) * global_pitch_center;
        let total_semitones =
            self.pitch_offset_semitones + self.fine_cents / 100.0 + center_correction;
        2.0_f32.powf(total_semitones / 12.0)
    }

    /// Effective formant shift ratio combining per-blob and global DAW-automatable formant shift.
    #[must_use]
    pub fn formant_ratio(&self, global_formant_shift: f32) -> f32 {
        let total = (self.formant_shift_semitones + global_formant_shift).clamp(-24.0, 24.0);
        2.0_f32.powf(total / 12.0)
    }
}

/// Immutable region snapshot consumed by the real-time audio thread.
#[derive(Clone, Debug)]
pub struct RenderRegion {
    pub region: PlaybackRegionData,
    pub algorithm: AlgorithmMode,
    pub source_sample_rate: f64,
    pub channels: Arc<Vec<Vec<f32>>>,
    pub residual: Arc<Vec<Vec<f32>>>,
    pub blobs: Vec<RenderBlob>,
}

/// Immutable, lock-free rendering plan handed off to the audio thread.
#[derive(Clone, Debug, Default)]
pub struct RenderPlan {
    pub regions: Vec<RenderRegion>,
    pub total_duration_seconds: f64,
}

/// Format a fractional MIDI note into human-readable note + cents (e.g., `"A4 +0¢"`).
#[must_use]
pub fn midi_to_note_name(midi: f32) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let nearest = midi.round() as i32;
    let cents = ((midi - nearest as f32) * 100.0).round() as i32;
    let pitch_class = nearest.rem_euclid(12) as usize;
    let octave = nearest.div_euclid(12) - 1;
    match cents.cmp(&0) {
        std::cmp::Ordering::Equal => format!("{}{}", NAMES[pitch_class], octave),
        std::cmp::Ordering::Greater => format!("{}{} +{}¢", NAMES[pitch_class], octave, cents),
        std::cmp::Ordering::Less => format!("{}{} {}¢", NAMES[pitch_class], octave, cents),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tempo_map_round_trips_beats_and_seconds() {
        let mut map = TempoMap {
            tempo_points: vec![
                TempoPoint {
                    time_seconds: 0.0,
                    quarter_position: 0.0,
                    bpm: 120.0,
                },
                TempoPoint {
                    time_seconds: 2.0,
                    quarter_position: 4.0,
                    bpm: 60.0,
                },
            ],
            time_signatures: vec![TimeSignaturePoint {
                quarter_position: 0.0,
                numerator: 4,
                denominator: 4,
            }],
        };
        map.normalize();

        assert!((map.seconds_to_beats(1.0) - 2.0).abs() < 1e-6);
        assert!((map.seconds_to_beats(4.0) - 6.0).abs() < 1e-6);
        assert!((map.beats_to_seconds(6.0) - 4.0).abs() < 1e-6);
        assert!((map.samples_to_beats(48_000.0, 48_000.0) - 2.0).abs() < 1e-6);
    }

    #[test]
    fn midi_note_name_formats_correctly() {
        assert_eq!(midi_to_note_name(69.0), "A4");
        assert_eq!(midi_to_note_name(60.0), "C4");
        assert_eq!(midi_to_note_name(69.15), "A4 +15¢");
        assert_eq!(midi_to_note_name(68.85), "A4 -15¢");
    }

    #[test]
    fn tempo_map_normalize_handles_empty_unsorted_and_invalid_entries() {
        let mut map = TempoMap {
            tempo_points: vec![
                TempoPoint {
                    time_seconds: 4.0,
                    quarter_position: 8.0,
                    bpm: 140.0,
                },
                TempoPoint {
                    time_seconds: 0.0,
                    quarter_position: 0.0,
                    bpm: f64::NAN,
                },
                TempoPoint {
                    time_seconds: 0.0,
                    quarter_position: 0.0,
                    bpm: 100.0,
                },
            ],
            time_signatures: vec![
                TimeSignaturePoint {
                    quarter_position: 8.0,
                    numerator: 3,
                    denominator: 4,
                },
                TimeSignaturePoint {
                    quarter_position: 0.0,
                    numerator: 0,
                    denominator: 4,
                },
                TimeSignaturePoint {
                    quarter_position: 0.0,
                    numerator: 4,
                    denominator: 4,
                },
            ],
        };
        map.normalize();

        assert_eq!(map.tempo_points.len(), 2);
        assert!((map.bpm_at_seconds(0.0) - 100.0).abs() < 1e-6);
        assert!((map.bpm_at_seconds(4.5) - 140.0).abs() < 1e-6);
        assert_eq!(map.time_signature_at_beat(0.0), (4, 4));
        assert_eq!(map.time_signature_at_beat(8.0), (3, 4));
        assert!((map.samples_to_beats(48_000.0, 0.0)).abs() < 1e-9);
    }

    #[test]
    fn note_blob_pitch_formant_mute_and_reset() {
        let mut blob = NoteBlob {
            id: 1,
            source_id: 1,
            start_sample: 0,
            duration_samples: 4096,
            detected_midi: 69.25,
            pitch_offset_semitones: 0.0,
            fine_cents: 0.0,
            formant_shift_semitones: 0.0,
            time_offset_samples: 0,
            end_offset_samples: 0,
            gain_db: 0.0,
            muted: false,
            rms_level: 0.7,
            sibilance_ratio: 0.05,
            kind: BlobKind::Melodic,
            pitch_contour: vec![69.25; 8],
            harmonic_track: None,
        };

        assert!(!blob.is_edited());
        assert!((blob.effective_midi() - 69.25).abs() < 1e-5);
        let centered_ratio = blob.pitch_ratio(1.0);
        assert!((centered_ratio - 2.0_f32.powf(-0.25 / 12.0)).abs() < 1e-5);

        blob.formant_shift_semitones = 7.0;
        assert!(blob.is_edited());
        assert!((blob.formant_ratio(5.0) - 2.0).abs() < 1e-5);

        blob.muted = true;
        blob.snap_to_nearest_semitone();
        assert!((blob.effective_midi() - 69.0).abs() < 1e-5);

        blob.pitch_offset_semitones = 12.0;
        blob.fine_cents = 0.0;
        assert!((blob.pitch_ratio(0.0) - 2.0).abs() < 1e-5);

        blob.reset_edits();
        assert!(!blob.is_edited());
        assert!(!blob.muted);
        assert!((blob.formant_shift_semitones).abs() < 1e-6);
        assert!((blob.effective_midi() - 69.25).abs() < 1e-5);
    }

    #[test]
    fn note_blob_edit_v1_json_deserializes_with_defaults() {
        let v1 = r#"{"blob_id":3,"pitch_offset_semitones":2.0,"fine_cents":-5.0,"time_offset_samples":120,"gain_db":1.0}"#;
        let parsed: NoteBlobEdit = serde_json::from_str(v1).expect("parse v1 edit");
        assert_eq!(parsed.blob_id, 3);
        assert!((parsed.formant_shift_semitones).abs() < 1e-6);
        assert!(!parsed.muted);
    }
}

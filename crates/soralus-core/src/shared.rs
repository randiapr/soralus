use crate::analysis::{AnalysisConfig, analyze_audio_source_full, apply_analysis_result};
use crate::io::{AudioLoadError, load_audio_file};
use crate::model::{
    AlgorithmMode, AnalysisStatus, AraStatusSnapshot, AudioModificationData, AudioModificationId,
    AudioSourceData, AudioSourceId, HarmonicTrack, NoteBlobEdit, NoteBlobId, NoteSeparation,
    PlaybackRegionData, RenderPlan, SeparationKind, SoralusDocument, TempoPoint,
    TimeSignaturePoint, VocalInputType,
};
use crate::separation;
use crossbeam_queue::ArrayQueue;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Number of stereo audio frames packed into one lock-free RT Transfer Capture chunk.
pub const TRANSFER_CHUNK_FRAMES: usize = 256;

/// Fixed-size, zero-allocation chunk pushed by the RT audio thread during Insert Transfer Capture
/// (enabling FL Studio & non-ARA DAW tracks to record incoming audio sample-accurately).
#[derive(Clone, Copy, Debug)]
pub struct TransferChunk {
    pub num_channels: u8,
    pub frames: u16,
    pub daw_sample_pos: i64,
    pub left: [f32; TRANSFER_CHUNK_FRAMES],
    pub right: [f32; TRANSFER_CHUNK_FRAMES],
}

impl Default for TransferChunk {
    fn default() -> Self {
        Self {
            num_channels: 2,
            frames: 0,
            daw_sample_pos: 0,
            left: [0.0; TRANSFER_CHUNK_FRAMES],
            right: [0.0; TRANSFER_CHUNK_FRAMES],
        }
    }
}

/// Lock-free commands posted from the UI thread to the real-time audio thread.
pub enum AudioCommand {
    StandalonePlay,
    StandaloneStop,
    StandaloneSeek(i64),
    StandaloneSetLoop {
        enabled: bool,
        start_samples: i64,
        end_samples: i64,
    },
    AuditionBlob {
        channels: Arc<Vec<Vec<f32>>>,
        residual: Arc<Vec<Vec<f32>>>,
        harmonic_track: Option<Arc<HarmonicTrack>>,
        algorithm: AlgorithmMode,
        source_sample_rate: f64,
        start_sample: usize,
        duration_samples: usize,
        pitch_ratio: f32,
        formant_ratio: f32,
        gain: f32,
    },
    AuditionPianoKey {
        midi_note: u8,
    },
    StopPianoKey,
}

/// Live progress snapshot for background file decoding and vocal analysis.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadingProgress {
    /// Human-readable status label (e.g., `"Analyzing my voice.wav"`).
    pub label: String,
    /// Completion fraction in `0.0..=1.0`.
    pub fraction: f32,
}

struct LoadingGuard<'a>(&'a SoralusSharedState);

impl Drop for LoadingGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_loading_progress();
    }
}

/// Serializable state payload for DAW/ARA archive persistence.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersistedEdits {
    pub version: u32,
    pub modifications: BTreeMap<AudioModificationId, BTreeMap<NoteBlobId, NoteBlobEdit>>,
    #[serde(default)]
    pub source_algorithms: BTreeMap<AudioSourceId, AlgorithmMode>,
    #[serde(default)]
    pub source_input_types: BTreeMap<AudioSourceId, VocalInputType>,
    #[serde(default)]
    pub source_separations: BTreeMap<AudioSourceId, Vec<NoteSeparation>>,
}

/// Per-instance shared state stored as a `#[skip]` field on `SoralusParams`.
///
/// Connects four subsystems without ever locking on the audio thread:
/// 1. ARA 2 document controller (`soralus-ara`)
/// 2. Background pitch/DNA/onset analysis workers & Insert Transfer Capture
/// 3. Interactive `egui` editor (`soralus-ui`)
/// 4. Real-time audio thread (`RenderEngine` in `soralus-plugin`)
pub struct SoralusSharedState {
    /// Active shared document storage. Starts pointing at this instance's
    /// standalone document, and swaps to the ARA 2 `DocumentController`'s
    /// shared document when bound by an ARA-capable host.
    document: RwLock<Arc<RwLock<SoralusDocument>>>,
    ara_status: RwLock<Arc<RwLock<AraStatusSnapshot>>>,
    /// Most-recent-wins lock-free handoff for rebuilt [`RenderPlan`] snapshots.
    pending_plan: ArrayQueue<Arc<RenderPlan>>,
    /// Lock-free UI -> audio thread command queue.
    audio_commands: ArrayQueue<AudioCommand>,
    /// Lock-free audio thread -> UI thread Transfer Capture queue (for FL Studio / insert mode).
    transfer_queue: ArrayQueue<TransferChunk>,
    /// Whether real-time Insert Transfer Capture is armed.
    transfer_armed: AtomicBool,
    /// Live playhead position in samples (written by audio thread, read by UI).
    playhead_samples: AtomicI64,
    /// Live sample rate (written by audio thread in `reset`, read by UI).
    sample_rate_bits: AtomicU64,
    /// Whether standalone playback is currently running (written by audio thread).
    standalone_playing: AtomicBool,
    /// Whether the DAW host transport is currently running (written by audio thread).
    daw_playing: AtomicBool,
    /// Monotonic revision bumped whenever document, blobs, or ARA status changes.
    revision: RwLock<Arc<AtomicU64>>,
    /// Last revision pushed into `pending_plan` for this instance.
    last_synced_revision: AtomicU64,
    /// Monotonic local source/mod/region ID allocator for standalone/transfer imports.
    next_local_id: AtomicU64,
    /// Active background loading / analysis progress (read by UI for progress bar).
    loading_progress: RwLock<Option<LoadingProgress>>,
}

impl Default for SoralusSharedState {
    fn default() -> Self {
        Self::new()
    }
}

impl SoralusSharedState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            document: RwLock::new(Arc::new(RwLock::new(SoralusDocument {
                name: "Untitled Soralus Session".to_string(),
                ..SoralusDocument::default()
            }))),
            ara_status: RwLock::new(Arc::new(RwLock::new(AraStatusSnapshot::default()))),
            pending_plan: ArrayQueue::new(1),
            audio_commands: ArrayQueue::new(64),
            transfer_queue: ArrayQueue::new(512),
            transfer_armed: AtomicBool::new(false),
            playhead_samples: AtomicI64::new(0),
            sample_rate_bits: AtomicU64::new(44_100.0_f64.to_bits()),
            standalone_playing: AtomicBool::new(false),
            daw_playing: AtomicBool::new(false),
            revision: RwLock::new(Arc::new(AtomicU64::new(1))),
            last_synced_revision: AtomicU64::new(0),
            next_local_id: AtomicU64::new(1),
            loading_progress: RwLock::new(None),
        }
    }

    /// Attach this plugin instance's shared state to an ARA 2 `DocumentController`'s
    /// shared document, status, and revision counter so multiple tracks/instances in
    /// the same DAW project view and edit the exact same ARA document seamlessly.
    pub fn attach_to_controller(&self, controller_state: &Self) {
        let doc = controller_state.doc_arc();
        let status = controller_state.status_arc();
        let rev = controller_state.rev_arc();
        *self
            .document
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::clone(&doc);
        *self
            .ara_status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = status;
        *self
            .revision
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = rev;
        let plan = doc
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .build_render_plan();
        self.publish_plan(plan);
    }

    fn doc_arc(&self) -> Arc<RwLock<SoralusDocument>> {
        Arc::clone(
            &self
                .document
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn status_arc(&self) -> Arc<RwLock<AraStatusSnapshot>> {
        Arc::clone(
            &self
                .ara_status
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn rev_arc(&self) -> Arc<AtomicU64> {
        Arc::clone(
            &self
                .revision
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub fn read_document<R>(&self, f: impl FnOnce(&SoralusDocument) -> R) -> R {
        let doc_arc = self.doc_arc();
        let guard = doc_arc
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&guard)
    }

    pub fn write_document<R>(&self, f: impl FnOnce(&mut SoralusDocument) -> R) -> R {
        let doc_arc = self.doc_arc();
        let mut guard = doc_arc
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = f(&mut guard);
        let plan = guard.build_render_plan();
        drop(guard);
        let rev = self.rev_arc().fetch_add(1, Ordering::Release) + 1;
        let _ = self.pending_plan.force_push(plan);
        self.last_synced_revision.store(rev, Ordering::Release);
        result
    }

    /// Call on the UI/main thread (e.g. each `egui` frame) so if another thread
    /// (such as the ARA `DocumentController`) mutated the shared document, this
    /// instance's audio thread receives the latest [`RenderPlan`] lock-free.
    pub fn sync_render_plan_if_stale(&self) {
        let current = self.revision();
        let synced = self.last_synced_revision.load(Ordering::Acquire);
        if current != synced {
            let plan = self.read_document(SoralusDocument::build_render_plan);
            let _ = self.pending_plan.force_push(plan);
            self.last_synced_revision.store(current, Ordering::Release);
        }
    }

    /// Push a freshly built render plan without re-locking when the caller already built one.
    pub fn publish_plan(&self, plan: Arc<RenderPlan>) {
        let rev = self.rev_arc().fetch_add(1, Ordering::Release) + 1;
        let _ = self.pending_plan.force_push(plan);
        self.last_synced_revision.store(rev, Ordering::Release);
    }

    /// Pop the latest rebuilt [`RenderPlan`] on the audio thread (wait-free).
    #[must_use]
    pub fn take_pending_plan(&self) -> Option<Arc<RenderPlan>> {
        self.pending_plan.pop()
    }

    /// Enqueue a UI command for the audio thread (wait-free).
    pub fn send_audio_command(&self, cmd: AudioCommand) {
        let _ = self.audio_commands.force_push(cmd);
    }

    /// Seek the local playback cursor immediately: updates the shared playhead
    /// position for instant UI feedback and sends `AudioCommand::StandaloneSeek`
    /// to the real-time audio thread.
    pub fn seek_playhead(&self, sample: i64) {
        let clamped = sample.max(0);
        self.playhead_samples.store(clamped, Ordering::Relaxed);
        self.send_audio_command(AudioCommand::StandaloneSeek(clamped));
    }

    /// Drain one pending UI command on the audio thread (wait-free).
    #[must_use]
    pub fn pop_audio_command(&self) -> Option<AudioCommand> {
        self.audio_commands.pop()
    }

    /// Arm or disarm real-time Insert Transfer Capture (for FL Studio / non-ARA insert slots).
    pub fn set_transfer_armed(&self, armed: bool) {
        if armed {
            while self.transfer_queue.pop().is_some() {}
        }
        self.transfer_armed.store(armed, Ordering::Release);
    }

    /// True while real-time Insert Transfer Capture is armed.
    #[must_use]
    pub fn is_transfer_armed(&self) -> bool {
        self.transfer_armed.load(Ordering::Acquire)
    }

    /// Push one captured audio chunk from the RT audio thread (wait-free, zero allocations).
    pub fn push_transfer_chunk(&self, chunk: TransferChunk) {
        let _ = self.transfer_queue.push(chunk);
    }

    /// Pop one captured audio chunk on the UI thread.
    #[must_use]
    pub fn pop_transfer_chunk(&self) -> Option<TransferChunk> {
        self.transfer_queue.pop()
    }

    /// Finalize an Insert Transfer Capture buffer, analyze it with the current algorithm mode,
    /// and place it on the timeline aligned to `start_sample`.
    pub fn finalize_transfer(
        &self,
        channels: Vec<Vec<f32>>,
        start_sample: i64,
        sample_rate: f64,
    ) -> Option<AudioSourceId> {
        if channels.first().is_none_or(Vec::is_empty) {
            return None;
        }
        let algorithm = self.current_algorithm_mode();
        let input_type = self.current_input_type();
        let id = self.next_local_id.fetch_add(1, Ordering::Relaxed);
        let name = format!("Transfer ({})", algorithm.short_label());
        let mut source = AudioSourceData::new(id, name.clone(), sample_rate, channels);
        source.input_type = input_type;
        let duration = source.duration_seconds();
        source.analysis_status = AnalysisStatus::Analyzing(0.0);
        let res = analyze_audio_source_full(
            &source,
            AnalysisConfig::for_vocal(algorithm, input_type),
            |_| {},
        );
        apply_analysis_result(&mut source, algorithm, res);

        let start_sec = (start_sample.max(0) as f64) / sample_rate.max(1.0);
        self.write_document(|doc| {
            doc.name.clone_from(&name);
            doc.sources.clear();
            doc.modifications.clear();
            doc.regions.clear();
            doc.sources.insert(id, source);
            doc.modifications.insert(
                id,
                AudioModificationData {
                    id,
                    source_id: id,
                    name,
                    edits: BTreeMap::new(),
                },
            );
            doc.regions.insert(
                id,
                PlaybackRegionData {
                    id,
                    modification_id: id,
                    start_in_playback_seconds: start_sec,
                    duration_in_playback_seconds: duration,
                    start_in_modification_seconds: 0.0,
                },
            );
        });
        self.set_transfer_armed(false);
        Some(id)
    }

    /// Update live transport telemetry from the audio thread (wait-free).
    pub fn set_transport_telemetry(
        &self,
        playhead_samples: i64,
        sample_rate: f64,
        standalone_playing: bool,
        daw_playing: bool,
    ) {
        self.playhead_samples
            .store(playhead_samples, Ordering::Relaxed);
        self.sample_rate_bits
            .store(sample_rate.to_bits(), Ordering::Relaxed);
        self.standalone_playing
            .store(standalone_playing, Ordering::Relaxed);
        self.daw_playing.store(daw_playing, Ordering::Relaxed);
    }

    #[must_use]
    pub fn playhead_samples(&self) -> i64 {
        self.playhead_samples.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn sample_rate(&self) -> f64 {
        f64::from_bits(self.sample_rate_bits.load(Ordering::Relaxed))
    }

    #[must_use]
    pub fn is_standalone_playing(&self) -> bool {
        self.standalone_playing.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn is_daw_playing(&self) -> bool {
        self.daw_playing.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.rev_arc().load(Ordering::Acquire)
    }

    /// Update the active background loading / analysis progress indicator.
    pub fn set_loading_progress(&self, label: impl Into<String>, fraction: f32) {
        let mut guard = self
            .loading_progress
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(LoadingProgress {
            label: label.into(),
            fraction: fraction.clamp(0.0, 1.0),
        });
    }

    /// Clear the active loading / analysis progress indicator.
    pub fn clear_loading_progress(&self) {
        let mut guard = self
            .loading_progress
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    /// Snapshot the current background loading / analysis progress, if any.
    #[must_use]
    pub fn loading_progress(&self) -> Option<LoadingProgress> {
        self.loading_progress
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// True while a background file load or re-analysis pass is running.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.loading_progress
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    pub fn set_ara_status(&self, status: AraStatusSnapshot) {
        let status_arc = self.status_arc();
        let mut guard = status_arc
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = status;
        drop(guard);
        self.rev_arc().fetch_add(1, Ordering::Release);
    }

    #[must_use]
    pub fn ara_status(&self) -> AraStatusSnapshot {
        self.status_arc()
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Active algorithm mode of the first loaded source (defaults to `AlgorithmMode::Melodic`).
    #[must_use]
    pub fn current_algorithm_mode(&self) -> AlgorithmMode {
        self.read_document(|doc| {
            doc.sources
                .values()
                .next()
                .map_or(AlgorithmMode::Melodic, |s| s.algorithm)
        })
    }

    /// Active vocal input type of the first loaded source (defaults to `VocalInputType::Voice`).
    #[must_use]
    pub fn current_input_type(&self) -> VocalInputType {
        self.read_document(|doc| {
            doc.sources
                .values()
                .next()
                .map_or(VocalInputType::Voice, |s| s.input_type)
        })
    }

    /// Switch all loaded audio sources to `algorithm`, re-analyze them off-lock, and publish
    /// an updated [`RenderPlan`].
    pub fn set_algorithm_mode(&self, algorithm: AlgorithmMode) {
        let input_type = self.current_input_type();
        self.reanalyze_all_sources(algorithm, input_type);
    }

    /// Switch the vocal detector `input_type` (`Voice`, `AltoTenor`, `Soprano`, `LowMale`) and
    /// re-analyze all loaded sources with the updated frequency bounds.
    pub fn set_input_type(&self, input_type: VocalInputType) {
        let algorithm = self.current_algorithm_mode();
        self.reanalyze_all_sources(algorithm, input_type);
    }

    fn reanalyze_all_sources(&self, algorithm: AlgorithmMode, input_type: VocalInputType) {
        let snapshots: Vec<(AudioSourceId, AudioSourceData)> = self.read_document(|doc| {
            doc.sources
                .iter()
                .map(|(&id, src)| (id, src.clone()))
                .collect()
        });
        if snapshots.is_empty() {
            return;
        }

        let _guard = LoadingGuard(self);
        let label = format!(
            "Analyzing ({}, {})…",
            algorithm.short_label(),
            input_type.label()
        );
        self.set_loading_progress(&label, 0.02);

        let total = snapshots.len().max(1) as f32;
        let mut analyzed = Vec::with_capacity(snapshots.len());
        let cfg = AnalysisConfig::for_vocal(algorithm, input_type);
        for (idx, (id, src)) in snapshots.into_iter().enumerate() {
            let base = idx as f32 / total;
            let res = analyze_audio_source_full(&src, cfg, |p| {
                self.set_loading_progress(&label, (base + p / total).clamp(0.02, 0.98));
            });
            analyzed.push((id, res));
        }

        self.write_document(|doc| {
            for (id, res) in analyzed {
                if let Some(src) = doc.sources.get_mut(&id) {
                    src.input_type = input_type;
                    apply_analysis_result(src, algorithm, res);
                }
            }
            for m in doc.modifications.values_mut() {
                m.edits.clear();
            }
        });
    }

    /// Load a local audio file in Standalone mode using `AlgorithmMode::Melodic` (default).
    ///
    /// # Errors
    /// Returns [`AudioLoadError`] if the audio file cannot be read or decoded.
    pub fn load_standalone_file(&self, path: &Path) -> Result<AudioSourceId, AudioLoadError> {
        self.load_standalone_file_with_algorithm(path, AlgorithmMode::Melodic)
    }

    /// Load a local audio file in Standalone mode and analyze it with the specified [`AlgorithmMode`].
    ///
    /// # Errors
    /// Returns [`AudioLoadError`] if the audio file cannot be read or decoded.
    pub fn load_standalone_file_with_algorithm(
        &self,
        path: &Path,
        algorithm: AlgorithmMode,
    ) -> Result<AudioSourceId, AudioLoadError> {
        self.load_standalone_file_with_vocal(path, algorithm, self.current_input_type())
    }

    /// Load a local audio file and analyze it with the specified [`AlgorithmMode`] and [`VocalInputType`].
    ///
    /// # Errors
    /// Returns [`AudioLoadError`] if the audio file cannot be read or decoded.
    pub fn load_standalone_file_with_vocal(
        &self,
        path: &Path,
        algorithm: AlgorithmMode,
        input_type: VocalInputType,
    ) -> Result<AudioSourceId, AudioLoadError> {
        let _guard = LoadingGuard(self);
        let file_label = path.file_name().and_then(|n| n.to_str()).unwrap_or("audio");
        self.set_loading_progress(format!("Decoding {file_label}…"), 0.05);

        let id = self.next_local_id.fetch_add(1, Ordering::Relaxed);
        let mut source = load_audio_file(path, id)?;
        source.input_type = input_type;
        let duration = source.duration_seconds();
        let name = source.name.clone();
        source.analysis_status = AnalysisStatus::Analyzing(0.0);

        let analyze_label = format!("Analyzing {name}…");
        self.set_loading_progress(&analyze_label, 0.10);
        let result = analyze_audio_source_full(
            &source,
            AnalysisConfig::for_vocal(algorithm, input_type),
            |p| {
                self.set_loading_progress(&analyze_label, 0.10 + p.clamp(0.0, 1.0) * 0.88);
            },
        );
        self.set_loading_progress(format!("Finalizing {name}…"), 0.99);
        apply_analysis_result(&mut source, algorithm, result);

        self.write_document(|doc| {
            doc.name.clone_from(&name);
            doc.sources.clear();
            doc.modifications.clear();
            doc.regions.clear();
            doc.sources.insert(id, source);
            doc.modifications.insert(
                id,
                AudioModificationData {
                    id,
                    source_id: id,
                    name,
                    edits: BTreeMap::new(),
                },
            );
            doc.regions.insert(
                id,
                PlaybackRegionData {
                    id,
                    modification_id: id,
                    start_in_playback_seconds: 0.0,
                    duration_in_playback_seconds: duration,
                    start_in_modification_seconds: 0.0,
                },
            );
        });

        self.send_audio_command(AudioCommand::StandaloneStop);
        self.seek_playhead(0);
        Ok(id)
    }

    /// Install a synthetic sung lead vocal phrase (C4-E4-G4-A4-C5 with vowel formants, vibrato,
    /// and natural consonant breath) so standalone / tests can be explored immediately.
    pub fn load_demo_melody(&self) {
        let sr = 48_000.0;
        let notes_hz = [261.63_f32, 329.63, 392.00, 440.00, 523.25];
        let mut samples = Vec::new();
        let mut seed = 0xA11C_E551_u32;
        for &hz in &notes_hz {
            let len = (sr * 0.42) as usize;
            for i in 0..len {
                let t = i as f32 / sr as f32;
                let env = (i as f32 / 600.0).min(1.0) * ((len - i) as f32 / 800.0).min(1.0);
                // Natural vocal vibrato + sung "Ah" vowel formant shaping (F1 ~730 Hz, F2 ~1150 Hz, F3 ~2450 Hz).
                let vib = 1.0 + 0.004 * (std::f32::consts::TAU * 5.2 * t).sin();
                let mut voice = 0.0_f32;
                for h in 1..=8usize {
                    let fh = hz * h as f32;
                    let f1 = (-0.5 * ((fh - 730.0) / 180.0).powi(2)).exp();
                    let f2 = 0.7 * (-0.5 * ((fh - 1150.0) / 240.0).powi(2)).exp();
                    let f3 = 0.35 * (-0.5 * ((fh - 2450.0) / 360.0).powi(2)).exp();
                    let amp = (0.14 + 0.36 * (f1 + f2 + f3)) / (h as f32).powf(0.55);
                    voice += amp * (std::f32::consts::TAU * fh * vib * t).sin();
                }
                samples.push(voice * env * 0.65);
            }
            // Brief natural breath/sibilance release between phrases.
            let gap_len = (sr * 0.08) as usize;
            for j in 0..gap_len {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let n = ((seed >> 9) as f32 / (1u32 << 23) as f32) * 2.0 - 1.0;
                let gt = j as f32 / sr as f32;
                let breath = if j < gap_len / 2 {
                    0.015 * n * (std::f32::consts::TAU * 6800.0 * gt).sin() * (-gt * 45.0).exp()
                } else {
                    0.0
                };
                samples.push(breath);
            }
        }
        let id = self.next_local_id.fetch_add(1, Ordering::Relaxed);
        let mut source = AudioSourceData::new(
            id,
            "Demo Lead Vocal (C4-C5)".to_string(),
            sr,
            vec![samples.clone(), samples],
        );
        let duration = source.duration_seconds();
        let res = analyze_audio_source_full(
            &source,
            AnalysisConfig::for_algorithm(AlgorithmMode::Melodic),
            |_| {},
        );
        apply_analysis_result(&mut source, AlgorithmMode::Melodic, res);

        self.write_document(|doc| {
            doc.name = "Demo Lead Vocal".to_string();
            doc.sources.clear();
            doc.modifications.clear();
            doc.regions.clear();
            doc.sources.insert(id, source);
            doc.modifications.insert(
                id,
                AudioModificationData {
                    id,
                    source_id: id,
                    name: "Demo Lead Vocal".to_string(),
                    edits: BTreeMap::new(),
                },
            );
            doc.regions.insert(
                id,
                PlaybackRegionData {
                    id,
                    modification_id: id,
                    start_in_playback_seconds: 0.0,
                    duration_in_playback_seconds: duration,
                    start_in_modification_seconds: 0.0,
                },
            );
        });
        self.send_audio_command(AudioCommand::StandaloneStop);
        self.seek_playhead(0);
    }

    /// Install a synthetic 3-part vocal harmony trio (Baritone C3, Tenor G3, Alto E4 with
    /// vowel formant shaping & breath onset) analyzed in `PolyphonicDna` mode so users and
    /// AI agents can immediately test isolating, muting, and retuning individual singers.
    pub fn load_demo_vocal_harmony(&self) {
        let sr = 48_000.0;
        let len = (sr * 1.4) as usize;
        let voices_hz = [130.81_f32, 196.00, 329.63]; // Baritone C3, Tenor G3, Alto E4
        let mut left = vec![0.0_f32; len];
        let mut right = vec![0.0_f32; len];
        let mut seed = 0x5EED_CAFE_u32;

        for i in 0..len {
            let t = i as f32 / sr as f32;
            let attack = (i as f32 / 1400.0).min(1.0);
            let sustain = 0.85 + 0.15 * (-t * 0.6).exp();
            let tail = ((len - i) as f32 / 1600.0).min(1.0);
            let env = attack * sustain * tail;

            // Gentle vocal breath aspiration at onset (captured cleanly in the unpitched residual).
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((seed >> 9) as f32 / (1u32 << 23) as f32) * 2.0 - 1.0;
            let breath =
                noise * 0.025 * (std::f32::consts::TAU * 5400.0 * t).sin() * (-t * 28.0).exp();

            let mut l_sum = breath;
            let mut r_sum = breath;
            for (v_idx, &f0) in voices_hz.iter().enumerate() {
                let mut voice_s = 0.0_f32;
                for h in 1..=6usize {
                    let fh = f0 * h as f32;
                    let formant = 0.45 + 0.55 * (-0.5 * ((fh - 780.0) / 340.0).powi(2)).exp();
                    let amp = (0.20 * formant) / (h as f32).powf(0.85);
                    voice_s += amp * (std::f32::consts::TAU * fh * t).sin();
                }
                let pan = match v_idx {
                    0 => -0.25_f32,
                    1 => 0.0,
                    _ => 0.25,
                };
                let lg = (1.0 - pan).clamp(0.5, 1.25);
                let rg = (1.0 + pan).clamp(0.5, 1.25);
                l_sum += voice_s * env * lg;
                r_sum += voice_s * env * rg;
            }
            left[i] = l_sum;
            right[i] = r_sum;
        }

        let id = self.next_local_id.fetch_add(1, Ordering::Relaxed);
        let mut source = AudioSourceData::new(
            id,
            "Demo Vocal Harmony (C3-G3-E4)".to_string(),
            sr,
            vec![left, right],
        );
        let duration = source.duration_seconds();
        let res = analyze_audio_source_full(
            &source,
            AnalysisConfig::for_algorithm(AlgorithmMode::PolyphonicDna),
            |_| {},
        );
        apply_analysis_result(&mut source, AlgorithmMode::PolyphonicDna, res);

        self.write_document(|doc| {
            doc.name = "Demo Vocal Harmony".to_string();
            doc.sources.clear();
            doc.modifications.clear();
            doc.regions.clear();
            doc.sources.insert(id, source);
            doc.modifications.insert(
                id,
                AudioModificationData {
                    id,
                    source_id: id,
                    name: "Demo Vocal Harmony".to_string(),
                    edits: BTreeMap::new(),
                },
            );
            doc.regions.insert(
                id,
                PlaybackRegionData {
                    id,
                    modification_id: id,
                    start_in_playback_seconds: 0.0,
                    duration_in_playback_seconds: duration,
                    start_in_modification_seconds: 0.0,
                },
            );
        });
        self.send_audio_command(AudioCommand::StandaloneStop);
        self.seek_playhead(0);
    }

    /// Update standalone tempo/meter cleanly.
    pub fn set_standalone_tempo(&self, bpm: f64, numerator: u32, denominator: u32) {
        self.write_document(|doc| {
            doc.tempo_map.tempo_points = vec![TempoPoint {
                time_seconds: 0.0,
                quarter_position: 0.0,
                bpm: bpm.clamp(20.0, 320.0),
            }];
            doc.tempo_map.time_signatures = vec![TimeSignaturePoint {
                quarter_position: 0.0,
                numerator: numerator.clamp(1, 16),
                denominator: denominator.clamp(1, 16),
            }];
            doc.tempo_map.normalize();
        });
    }

    /// Mutate or insert a note-blob edit on a specific modification and rebuild the audio plan.
    pub fn upsert_blob_edit(&self, mod_id: AudioModificationId, edit: NoteBlobEdit) {
        self.write_document(|doc| {
            if let Some(m) = doc.modifications.get_mut(&mod_id) {
                m.edits.insert(edit.blob_id, edit);
            }
        });
    }

    /// Adjust the end-edge timing offset of `blob_id` on `mod_id`.
    ///
    /// If the separation between `blob_id` and its following note is [`SeparationKind::Soft`],
    /// the following note's `time_offset_samples` moves along with it so no gap opens.
    /// If [`SeparationKind::Hard`] (or no separation), the following note stays independent.
    pub fn adjust_note_end_timing(
        &self,
        mod_id: AudioModificationId,
        blob_id: NoteBlobId,
        new_end_offset_samples: i64,
    ) {
        self.write_document(|doc| {
            let Some(source_id) = doc.modifications.get(&mod_id).map(|m| m.source_id) else {
                return;
            };
            let soft_next_id = doc.sources.get(&source_id).and_then(|src| {
                src.separations.iter().find_map(|s| {
                    if s.left_blob_id == blob_id && s.kind == SeparationKind::Soft {
                        Some(s.right_blob_id)
                    } else {
                        None
                    }
                })
            });

            let eff_blobs = doc.effective_blobs_for_modification(mod_id);
            let Some(mut cur_edit) = eff_blobs
                .iter()
                .find(|b| b.id == blob_id)
                .map(crate::model::NoteBlob::to_edit)
            else {
                return;
            };
            cur_edit.end_offset_samples = new_end_offset_samples;

            let next_edit = soft_next_id.and_then(|nid| {
                eff_blobs.iter().find(|b| b.id == nid).map(|nb| {
                    let mut e = nb.to_edit();
                    e.time_offset_samples = new_end_offset_samples;
                    e
                })
            });

            if let Some(m) = doc.modifications.get_mut(&mod_id) {
                m.edits.insert(blob_id, cur_edit);
                if let Some(ne) = next_edit {
                    m.edits.insert(ne.blob_id, ne);
                }
            }
        });
    }

    /// Split one or more (potentially overlapping) note blobs at `split_sample` (source samples).
    pub fn split_notes_at_sample(
        &self,
        mod_id: AudioModificationId,
        blob_ids: &[NoteBlobId],
        split_sample: usize,
    ) -> Vec<(NoteBlobId, NoteBlobId)> {
        self.write_document(|doc| {
            let Some(source_id) = doc.modifications.get(&mod_id).map(|m| m.source_id) else {
                return Vec::new();
            };
            let Some(mut source) = doc.sources.remove(&source_id) else {
                return Vec::new();
            };
            let pairs = separation::split_blobs_at_sample(
                &mut source,
                &mut doc.modifications,
                blob_ids,
                split_sample,
            );
            doc.sources.insert(source_id, source);
            pairs
        })
    }

    /// Automatically separate one or more note blobs ("Separate Note" command).
    pub fn auto_separate_notes(
        &self,
        mod_id: AudioModificationId,
        blob_ids: &[NoteBlobId],
    ) -> Vec<(NoteBlobId, NoteBlobId)> {
        self.write_document(|doc| {
            let Some(source_id) = doc.modifications.get(&mod_id).map(|m| m.source_id) else {
                return Vec::new();
            };
            let Some(mut source) = doc.sources.remove(&source_id) else {
                return Vec::new();
            };
            let pairs =
                separation::auto_separate_blobs(&mut source, &mut doc.modifications, blob_ids);
            doc.sources.insert(source_id, source);
            pairs
        })
    }

    /// Separate one or more melodic notes along pronounced pitch-curve slopes ("Separate Notes as Trills").
    ///
    /// # Errors
    /// Returns an error string if the active algorithm is not [`AlgorithmMode::Melodic`].
    pub fn separate_notes_as_trills(
        &self,
        mod_id: AudioModificationId,
        blob_ids: &[NoteBlobId],
    ) -> Result<Vec<NoteBlobId>, &'static str> {
        self.write_document(|doc| {
            let Some(source_id) = doc.modifications.get(&mod_id).map(|m| m.source_id) else {
                return Err("unknown modification");
            };
            let Some(mut source) = doc.sources.remove(&source_id) else {
                return Err("unknown audio source");
            };
            if source.algorithm != AlgorithmMode::Melodic {
                doc.sources.insert(source_id, source);
                return Err("Separate Notes as Trills is only available in Melodic mode");
            }
            let mut created = Vec::new();
            for &bid in blob_ids {
                created.extend(separation::separate_blob_as_trills(
                    &mut source,
                    &mut doc.modifications,
                    bid,
                ));
            }
            doc.sources.insert(source_id, source);
            Ok(created)
        })
    }

    /// Move one or more note separations horizontally to their new target source sample positions.
    pub fn move_separations(
        &self,
        mod_id: AudioModificationId,
        moves: &[(NoteBlobId, NoteBlobId, usize)],
    ) -> usize {
        self.write_document(|doc| {
            let Some(source_id) = doc.modifications.get(&mod_id).map(|m| m.source_id) else {
                return 0;
            };
            let Some(mut source) = doc.sources.remove(&source_id) else {
                return 0;
            };
            let mut count = 0usize;
            for &(left_id, right_id, target_sample) in moves {
                if separation::move_separation(
                    &mut source,
                    &mut doc.modifications,
                    left_id,
                    right_id,
                    target_sample,
                ) {
                    count += 1;
                }
            }
            doc.sources.insert(source_id, source);
            count
        })
    }

    /// Remove one or more note separations by merging each `(left_id, right_id)` pair.
    pub fn remove_separations(
        &self,
        mod_id: AudioModificationId,
        pairs: &[(NoteBlobId, NoteBlobId)],
    ) -> usize {
        self.write_document(|doc| {
            let Some(source_id) = doc.modifications.get(&mod_id).map(|m| m.source_id) else {
                return 0;
            };
            let Some(mut source) = doc.sources.remove(&source_id) else {
                return 0;
            };
            // Process from rightmost to leftmost so chained removals resolve cleanly!
            let mut ordered: Vec<(usize, NoteBlobId, NoteBlobId)> = pairs
                .iter()
                .filter_map(|&(l, r)| {
                    let pos = source
                        .detected_blobs
                        .iter()
                        .find(|b| b.id == l)
                        .map(crate::model::NoteBlob::logical_start_sample)?;
                    Some((pos, l, r))
                })
                .collect();
            ordered.sort_by_key(|a| std::cmp::Reverse(a.0));

            let mut removed = 0usize;
            for (_pos, left_id, right_id) in ordered {
                if separation::merge_blobs(&mut source, &mut doc.modifications, left_id, right_id)
                    .is_some()
                {
                    removed += 1;
                }
            }
            doc.sources.insert(source_id, source);
            removed
        })
    }

    /// Merge a single selected note with the note that immediately follows it ("Merge Notes").
    pub fn merge_note_with_next(
        &self,
        mod_id: AudioModificationId,
        blob_id: NoteBlobId,
    ) -> Option<NoteBlobId> {
        self.write_document(|doc| {
            let source_id = doc.modifications.get(&mod_id)?.source_id;
            let mut source = doc.sources.remove(&source_id)?;
            let next_id = separation::find_following_blob_id(&source, blob_id);
            let res = next_id.and_then(|rid| {
                separation::merge_blobs(&mut source, &mut doc.modifications, blob_id, rid)
            });
            doc.sources.insert(source_id, source);
            res
        })
    }

    /// Toggle separation type (`Soft` <-> `Hard`) on one or more separations.
    ///
    /// # Errors
    /// Returns an error message if none of the separations could be toggled (e.g., original hard separation).
    pub fn toggle_separations_kind(
        &self,
        mod_id: AudioModificationId,
        pairs: &[(NoteBlobId, NoteBlobId)],
    ) -> Result<Vec<(NoteBlobId, NoteBlobId, SeparationKind)>, &'static str> {
        self.write_document(|doc| {
            let Some(source_id) = doc.modifications.get(&mod_id).map(|m| m.source_id) else {
                return Err("unknown modification");
            };
            let Some(source) = doc.sources.get_mut(&source_id) else {
                return Err("unknown audio source");
            };
            let mut toggled = Vec::new();
            let mut last_err = "separation not found";
            for &(l, r) in pairs {
                match separation::toggle_separation_kind(source, l, r) {
                    Ok(kind) => toggled.push((l, r, kind)),
                    Err(e) => last_err = e,
                }
            }
            if toggled.is_empty() {
                Err(last_err)
            } else {
                Ok(toggled)
            }
        })
    }

    /// Explicitly set the separation type (`Soft` or `Hard`) for `(left_id, right_id)`.
    ///
    /// # Errors
    /// Returns an error if the separation does not exist or cannot be converted to `Soft`.
    pub fn set_separation_kind(
        &self,
        mod_id: AudioModificationId,
        left_id: NoteBlobId,
        right_id: NoteBlobId,
        kind: SeparationKind,
    ) -> Result<SeparationKind, &'static str> {
        self.write_document(|doc| {
            let Some(source_id) = doc.modifications.get(&mod_id).map(|m| m.source_id) else {
                return Err("unknown modification");
            };
            let Some(source) = doc.sources.get_mut(&source_id) else {
                return Err("unknown audio source");
            };
            separation::set_separation_kind(source, left_id, right_id, kind)
        })
    }

    /// Reset all blob edits across all modifications.
    pub fn reset_all_edits(&self) {
        self.write_document(|doc| {
            for m in doc.modifications.values_mut() {
                m.edits.clear();
            }
        });
    }

    /// Trigger a short piano reference tone for `midi_note` (0..=127) when clicking the piano keyboard.
    pub fn audition_piano_key(&self, midi_note: u8) {
        self.send_audio_command(AudioCommand::AuditionPianoKey {
            midi_note: midi_note.min(127),
        });
    }

    /// Smoothly release any active piano keyboard preview tone.
    pub fn stop_piano_key(&self) {
        self.send_audio_command(AudioCommand::StopPianoKey);
    }

    /// Trigger a short audio audition of a specific blob reflecting pitch center and global formant shift.
    pub fn audition_blob(
        &self,
        mod_id: AudioModificationId,
        blob_id: NoteBlobId,
        pitch_center: f32,
        global_formant_shift: f32,
    ) {
        let cmd = self.read_document(|doc| {
            let m = doc.modifications.get(&mod_id)?;
            let src = doc.sources.get(&m.source_id)?;
            let blobs = doc.effective_blobs_for_modification(mod_id);
            let blob = blobs.into_iter().find(|b| b.id == blob_id)?;
            Some(AudioCommand::AuditionBlob {
                channels: Arc::clone(&src.channels),
                residual: Arc::clone(&src.residual),
                harmonic_track: blob.harmonic_track.clone(),
                algorithm: src.algorithm,
                source_sample_rate: src.sample_rate,
                start_sample: blob.start_sample,
                duration_samples: blob.duration_samples,
                pitch_ratio: blob.pitch_ratio(pitch_center),
                formant_ratio: blob.formant_ratio(global_formant_shift),
                gain: if blob.muted {
                    0.0
                } else {
                    10.0_f32.powf(blob.gain_db / 20.0)
                },
            })
        });
        if let Some(cmd) = cmd {
            self.send_audio_command(cmd);
        }
    }

    /// Serialize user note-blob edits and source algorithms to JSON bytes (for DAW state & ARA archives).
    #[must_use]
    pub fn serialize_edits(&self) -> Vec<u8> {
        let payload = self.read_document(|doc| PersistedEdits {
            version: 3,
            modifications: doc
                .modifications
                .iter()
                .map(|(&id, m)| (id, m.edits.clone()))
                .collect(),
            source_algorithms: doc
                .sources
                .iter()
                .map(|(&id, s)| (id, s.algorithm))
                .collect(),
            source_input_types: doc
                .sources
                .iter()
                .map(|(&id, s)| (id, s.input_type))
                .collect(),
            source_separations: doc
                .sources
                .iter()
                .map(|(&id, s)| (id, s.separations.clone()))
                .collect(),
        });
        serde_json::to_vec(&payload).unwrap_or_default()
    }

    /// Restore user note-blob edits from JSON bytes (compatible with v1, v2, and v3 archives).
    pub fn deserialize_edits(&self, bytes: &[u8]) -> bool {
        let Ok(payload) = serde_json::from_slice::<PersistedEdits>(bytes) else {
            return false;
        };
        self.write_document(|doc| {
            for (mod_id, edits) in payload.modifications {
                if let Some(m) = doc.modifications.get_mut(&mod_id) {
                    m.edits = edits;
                }
            }
            for (src_id, seps) in payload.source_separations {
                if let Some(s) = doc.sources.get_mut(&src_id) {
                    for persisted in seps {
                        if let Some(existing) = s.separations.iter_mut().find(|cur| {
                            cur.left_blob_id == persisted.left_blob_id
                                && cur.right_blob_id == persisted.right_blob_id
                        }) {
                            existing.kind = persisted.kind;
                            existing.can_be_soft = persisted.can_be_soft;
                        }
                    }
                }
            }
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AraRoleSummary;

    #[test]
    fn shared_state_controller_attachment_syncs_across_instances() {
        let controller = SoralusSharedState::new();
        let track_a = SoralusSharedState::new();
        let track_b = SoralusSharedState::new();

        track_a.attach_to_controller(&controller);
        track_b.attach_to_controller(&controller);

        controller.load_demo_melody();
        controller.set_ara_status(AraStatusSnapshot {
            connected: true,
            document_name: "Multi-Track DAW".to_string(),
            roles: AraRoleSummary {
                playback_renderer: true,
                editor_renderer: true,
                editor_view: true,
            },
            source_count: 1,
            region_count: 1,
            analysis_progress: 1.0,
        });

        assert_eq!(track_a.ara_status().document_name, "Multi-Track DAW");
        assert!(track_b.ara_status().connected);
        let blobs_b = track_b.read_document(|d| {
            d.sources
                .values()
                .map(|s| s.detected_blobs.len())
                .sum::<usize>()
        });
        assert_eq!(blobs_b, 5);

        track_b.sync_render_plan_if_stale();
        let plan = track_b.take_pending_plan().expect("pending render plan");
        assert_eq!(plan.regions.len(), 1);
    }

    #[test]
    fn shared_state_edits_serialize_audition_and_reset() {
        let state = SoralusSharedState::new();
        state.load_demo_melody();
        state.set_standalone_tempo(142.0, 3, 4);
        state.read_document(|d| {
            assert!((d.tempo_map.bpm_at_seconds(0.0) - 142.0).abs() < 1e-6);
            assert_eq!(d.tempo_map.time_signature_at_beat(0.0), (3, 4));
        });

        let mod_id = state.read_document(|d| *d.modifications.keys().next().unwrap());
        state.upsert_blob_edit(
            mod_id,
            NoteBlobEdit {
                blob_id: 1,
                pitch_offset_semitones: -2.0,
                fine_cents: 15.0,
                formant_shift_semitones: 3.5,
                time_offset_samples: -240,
                end_offset_samples: 0,
                gain_db: 1.5,
                muted: true,
            },
        );

        let bytes = state.serialize_edits();
        state.reset_all_edits();
        assert!(state.read_document(|d| d.modifications[&mod_id].edits.is_empty()));
        assert!(state.deserialize_edits(&bytes));
        assert!(!state.deserialize_edits(b"not-valid-json"));

        state.read_document(|d| {
            let e = d.modifications[&mod_id].edits.get(&1).unwrap();
            assert!((e.pitch_offset_semitones - (-2.0)).abs() < 1e-6);
            assert!((e.formant_shift_semitones - 3.5).abs() < 1e-6);
            assert!(e.muted);
            assert_eq!(e.time_offset_samples, -240);
        });

        while state.pop_audio_command().is_some() {}
        state.audition_blob(mod_id, 1, 0.0, 0.0);
        assert!(matches!(
            state.pop_audio_command(),
            Some(AudioCommand::AuditionBlob { .. })
        ));
    }

    #[test]
    fn shared_state_transfer_capture_and_demo_vocal_harmony_work() {
        let state = SoralusSharedState::new();
        state.load_demo_vocal_harmony();
        assert_eq!(state.current_algorithm_mode(), AlgorithmMode::PolyphonicDna);
        let harmony_count = state.read_document(|d| {
            d.sources
                .values()
                .map(|s| s.detected_blobs.len())
                .sum::<usize>()
        });
        assert!(
            harmony_count >= 3,
            "expected >= 3 polyphonic vocal harmony blobs, got {harmony_count}"
        );

        // Test lock-free Transfer Capture queue & timeline alignment.
        state.set_algorithm_mode(AlgorithmMode::Melodic);
        state.set_transfer_armed(true);
        assert!(state.is_transfer_armed());
        let sr = 48_000.0;
        let len = 12_000usize;
        let tone: Vec<f32> = (0..len)
            .map(|i| 0.4 * (std::f32::consts::TAU * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        let src_id = state
            .finalize_transfer(vec![tone.clone(), tone], 48_000, sr)
            .expect("finalize transfer");
        assert!(!state.is_transfer_armed());
        state.read_document(|doc| {
            let reg = doc.regions.get(&src_id).expect("transfer region");
            assert!((reg.start_in_playback_seconds - 1.0).abs() < 1e-6);
            assert_eq!(doc.sources[&src_id].detected_blobs.len(), 1);
        });
    }

    #[test]
    fn soft_separation_links_end_timing_while_hard_keeps_notes_independent() {
        let state = SoralusSharedState::new();
        state.load_demo_melody();
        let (mod_id, first_id, mid_sample) = state.read_document(|doc| {
            let mod_id = *doc.modifications.keys().next().unwrap();
            let src = doc.sources.values().next().unwrap();
            let b = &src.detected_blobs[0];
            let mid = usize::midpoint(b.logical_start_sample(), b.logical_end_sample());
            (mod_id, b.id, mid)
        });

        let pairs = state.split_notes_at_sample(mod_id, &[first_id], mid_sample);
        assert_eq!(pairs.len(), 1);
        let (left_id, right_id) = pairs[0];

        // Initially Soft: adjusting left's end moves right's start identically.
        state.adjust_note_end_timing(mod_id, left_id, 600);
        state.read_document(|doc| {
            let blobs = doc.effective_blobs_for_modification(mod_id);
            let left = blobs.iter().find(|b| b.id == left_id).unwrap();
            let right = blobs.iter().find(|b| b.id == right_id).unwrap();
            assert_eq!(left.end_offset_samples, 600);
            assert_eq!(right.time_offset_samples, 600);
        });

        // Switch to Hard: adjusting left's end no longer affects right's start.
        assert_eq!(
            state.set_separation_kind(mod_id, left_id, right_id, SeparationKind::Hard),
            Ok(SeparationKind::Hard)
        );
        state.adjust_note_end_timing(mod_id, left_id, -300);
        state.read_document(|doc| {
            let blobs = doc.effective_blobs_for_modification(mod_id);
            let left = blobs.iter().find(|b| b.id == left_id).unwrap();
            let right = blobs.iter().find(|b| b.id == right_id).unwrap();
            assert_eq!(left.end_offset_samples, -300);
            assert_eq!(right.time_offset_samples, 600);
        });
    }
}

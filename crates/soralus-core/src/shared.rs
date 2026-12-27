use crate::analysis::{AnalysisConfig, analyze_audio_source};
use crate::io::{AudioLoadError, load_audio_file};
use crate::model::{
    AnalysisStatus, AraStatusSnapshot, AudioModificationData, AudioModificationId, AudioSourceData,
    AudioSourceId, NoteBlobEdit, NoteBlobId, PlaybackRegionData, RenderPlan, SoralusDocument,
    TempoPoint, TimeSignaturePoint,
};
use crossbeam_queue::ArrayQueue;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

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
        source_sample_rate: f64,
        start_sample: usize,
        duration_samples: usize,
        pitch_ratio: f32,
        gain: f32,
    },
}

/// Serializable state payload for DAW/ARA archive persistence.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersistedEdits {
    pub version: u32,
    pub modifications: BTreeMap<AudioModificationId, BTreeMap<NoteBlobId, NoteBlobEdit>>,
}

/// Per-instance shared state stored as a `#[skip]` field on `SoralusParams`.
///
/// Connects four subsystems without ever locking on the audio thread:
/// 1. ARA 2 document controller (`soralus-ara`)
/// 2. Background pitch/onset analysis workers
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
    /// Monotonic local source/mod/region ID allocator for standalone file imports.
    next_local_id: AtomicU64,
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
            playhead_samples: AtomicI64::new(0),
            sample_rate_bits: AtomicU64::new(44_100.0_f64.to_bits()),
            standalone_playing: AtomicBool::new(false),
            daw_playing: AtomicBool::new(false),
            revision: RwLock::new(Arc::new(AtomicU64::new(1))),
            last_synced_revision: AtomicU64::new(0),
            next_local_id: AtomicU64::new(1),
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

    /// Drain one pending UI command on the audio thread (wait-free).
    #[must_use]
    pub fn pop_audio_command(&self) -> Option<AudioCommand> {
        self.audio_commands.pop()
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

    /// Load a local audio file in Standalone mode, populate a source + modification + region,
    /// and analyze it into note blobs.
    ///
    /// # Errors
    /// Returns [`AudioLoadError`] if the audio file cannot be read or decoded.
    pub fn load_standalone_file(&self, path: &Path) -> Result<AudioSourceId, AudioLoadError> {
        let id = self.next_local_id.fetch_add(1, Ordering::Relaxed);
        let mut source = load_audio_file(path, id)?;
        let duration = source.duration_seconds();
        let name = source.name.clone();
        source.analysis_status = AnalysisStatus::Analyzing(0.0);

        let blobs = analyze_audio_source(&source, AnalysisConfig::default(), |_| {});
        source.detected_blobs = blobs;
        source.analysis_status = AnalysisStatus::Ready;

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

        self.send_audio_command(AudioCommand::StandaloneSeek(0));
        Ok(id)
    }

    /// Install a synthetic demo melody (C4-E4-G4-A4) so standalone / tests can be explored immediately.
    pub fn load_demo_melody(&self) {
        let sr = 48_000.0;
        let notes_hz = [261.63_f32, 329.63, 392.00, 440.00, 523.25];
        let mut samples = Vec::new();
        for &hz in &notes_hz {
            let len = (sr * 0.42) as usize;
            for i in 0..len {
                let t = i as f32 / sr as f32;
                let env = (i as f32 / 600.0).min(1.0) * ((len - i) as f32 / 800.0).min(1.0);
                // Slight natural vibrato + 2nd harmonic so pitch contour is visible in blobs!
                let vib = 1.0 + 0.004 * (std::f32::consts::TAU * 5.2 * t).sin();
                let s = 0.45 * (std::f32::consts::TAU * hz * vib * t).sin()
                    + 0.15 * (std::f32::consts::TAU * 2.0 * hz * vib * t).sin();
                samples.push(s * env);
            }
            samples.extend(std::iter::repeat_n(0.0_f32, (sr * 0.08) as usize));
        }
        let id = self.next_local_id.fetch_add(1, Ordering::Relaxed);
        let mut source = AudioSourceData::new(
            id,
            "Demo Melody (C4-C5)".to_string(),
            sr,
            vec![samples.clone(), samples],
        );
        let duration = source.duration_seconds();
        source.detected_blobs = analyze_audio_source(&source, AnalysisConfig::default(), |_| {});
        source.analysis_status = AnalysisStatus::Ready;

        self.write_document(|doc| {
            doc.name = "Demo Melody".to_string();
            doc.sources.clear();
            doc.modifications.clear();
            doc.regions.clear();
            doc.sources.insert(id, source);
            doc.modifications.insert(
                id,
                AudioModificationData {
                    id,
                    source_id: id,
                    name: "Demo Melody".to_string(),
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
        self.send_audio_command(AudioCommand::StandaloneSeek(0));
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

    /// Reset all blob edits across all modifications.
    pub fn reset_all_edits(&self) {
        self.write_document(|doc| {
            for m in doc.modifications.values_mut() {
                m.edits.clear();
            }
        });
    }

    /// Trigger a short audio audition of a specific blob.
    pub fn audition_blob(
        &self,
        mod_id: AudioModificationId,
        blob_id: NoteBlobId,
        pitch_center: f32,
    ) {
        let cmd = self.read_document(|doc| {
            let m = doc.modifications.get(&mod_id)?;
            let src = doc.sources.get(&m.source_id)?;
            let blobs = doc.effective_blobs_for_modification(mod_id);
            let blob = blobs.into_iter().find(|b| b.id == blob_id)?;
            Some(AudioCommand::AuditionBlob {
                channels: Arc::clone(&src.channels),
                source_sample_rate: src.sample_rate,
                start_sample: blob.start_sample,
                duration_samples: blob.duration_samples,
                pitch_ratio: blob.pitch_ratio(pitch_center),
                gain: 10.0_f32.powf(blob.gain_db / 20.0),
            })
        });
        if let Some(cmd) = cmd {
            self.send_audio_command(cmd);
        }
    }

    /// Serialize user note-blob edits to JSON bytes (for DAW state & ARA archives).
    #[must_use]
    pub fn serialize_edits(&self) -> Vec<u8> {
        let payload = self.read_document(|doc| PersistedEdits {
            version: 1,
            modifications: doc
                .modifications
                .iter()
                .map(|(&id, m)| (id, m.edits.clone()))
                .collect(),
        });
        serde_json::to_vec(&payload).unwrap_or_default()
    }

    /// Restore user note-blob edits from JSON bytes.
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

        // Both attached plugin instances observe the controller's document & ARA status.
        assert_eq!(track_a.ara_status().document_name, "Multi-Track DAW");
        assert!(track_b.ara_status().connected);
        let blobs_b = track_b.read_document(|d| {
            d.sources
                .values()
                .map(|s| s.detected_blobs.len())
                .sum::<usize>()
        });
        assert_eq!(blobs_b, 5);

        // Stale-plan sync pushes the rebuilt RenderPlan into track_b's audio handoff queue.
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
                time_offset_samples: -240,
                gain_db: 1.5,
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
            assert_eq!(e.time_offset_samples, -240);
        });

        // Drain the initial StandaloneSeek(0) enqueued by load_demo_melody().
        while state.pop_audio_command().is_some() {}
        state.audition_blob(mod_id, 1, 0.0);
        assert!(matches!(
            state.pop_audio_command(),
            Some(AudioCommand::AuditionBlob { .. })
        ));
    }
}

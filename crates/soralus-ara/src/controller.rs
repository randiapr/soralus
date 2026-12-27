use ara2_bridge::core::{
    ApiGeneration, AraError, AudioModificationProperties, AudioSourceProperties, BarSignatures,
    ContentGrade, ContentTimeRange, ContentUpdateScopes, DocumentProperties, FilterSelection,
    MusicalContextProperties, NoteEvent, Notes, PlaybackRegionProperties, RegionSequenceProperties,
    RestoreFilter, StoreFilter, Tempo,
};
use ara2_bridge::plugin::{
    AnalysisEmitter, AnalysisProvider, AudioModifications, AudioSources, ContentObject,
    ContentProvider, ContentReaderSnapshot, ContentSnapshot, CreateContext, DocumentLifecycle,
    HostContentScope, MusicalContexts, PartialPersistence, Persistence, PlaybackRegions, Plugin,
    PluginBuilder, RegionSequences, UpdateEmitter,
};
use ara2_bridge::sys::kARAContentTypeNotes;
use soralus_core::{
    AlgorithmMode, AnalysisConfig, AnalysisStatus, AraRoleSummary, AraStatusSnapshot,
    AudioModificationData, AudioModificationId, AudioSourceData, AudioSourceId, PlaybackRegionData,
    PlaybackRegionId, SoralusSharedState, TempoPoint, TimeSignaturePoint,
    analyze_audio_source_full, apply_analysis_result,
};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Chunk size (in frames) used when pulling random-access host audio via `HostAudioReader`.
const HOST_READ_CHUNK_FRAMES: usize = 8192;

/// Retained application state per ARA `MusicalContext`.
pub struct AraMusicalContextState {
    pub id: u64,
}

/// Retained application state per ARA `RegionSequence`.
pub struct AraRegionSequenceState {
    pub id: u64,
}

/// Retained application state per ARA `AudioSource`.
pub struct AraAudioSourceState {
    pub id: AudioSourceId,
    pub name: String,
    pub sample_count: usize,
    pub sample_rate: f64,
    pub channel_count: usize,
    pub samples_loaded: bool,
}

/// Retained application state per ARA `AudioModification`.
pub struct AraAudioModificationState {
    pub id: AudioModificationId,
    pub source_id: AudioSourceId,
}

/// Retained application state per ARA `PlaybackRegion`.
pub struct AraPlaybackRegionState {
    pub id: PlaybackRegionId,
    pub modification_id: AudioModificationId,
}

/// Soralus ARA 2.3 document model implementing all required `ara2-bridge` traits.
pub struct SoralusAraModel {
    shared: Arc<SoralusSharedState>,
    analysis_emitter: Option<AnalysisEmitter>,
    update_emitter: Option<UpdateEmitter>,
    generation: ApiGeneration,
    next_id: u64,
    /// Track the last-created source/modification ID for fallback association when
    /// `CreateContext::realtime_key` is assigned sequentially.
    last_source_id: Option<AudioSourceId>,
    last_modification_id: Option<AudioModificationId>,
}

impl SoralusAraModel {
    #[must_use]
    pub fn new(shared: Arc<SoralusSharedState>) -> Self {
        Self {
            shared,
            analysis_emitter: None,
            update_emitter: None,
            generation: ApiGeneration::V23Final,
            next_id: 1,
            last_source_id: None,
            last_modification_id: None,
        }
    }

    #[must_use]
    pub fn shared(&self) -> Arc<SoralusSharedState> {
        Arc::clone(&self.shared)
    }

    fn alloc_id(&mut self, ctx: &CreateContext) -> u64 {
        if let Some(key) = ctx.realtime_key() {
            key
        } else {
            let id = self.next_id;
            self.next_id += 1;
            id
        }
    }

    fn refresh_status(&self) {
        let (doc_name, source_count, region_count, progress) = self.shared.read_document(|doc| {
            let total = doc.sources.len().max(1) as f32;
            let done: f32 = doc
                .sources
                .values()
                .map(|s| match s.analysis_status {
                    AnalysisStatus::Pending => 0.0,
                    AnalysisStatus::Analyzing(p) => p,
                    AnalysisStatus::Ready => 1.0,
                })
                .sum();
            (
                doc.name.clone(),
                doc.sources.len(),
                doc.regions.len(),
                if doc.sources.is_empty() {
                    1.0
                } else {
                    (done / total).clamp(0.0, 1.0)
                },
            )
        });
        let mut status = self.shared.ara_status();
        status.connected = true;
        status.document_name = doc_name;
        status.source_count = source_count;
        status.region_count = region_count;
        status.analysis_progress = progress;
        self.shared.set_ara_status(status);
    }

    /// Pull tempo entries and bar signatures directly from the ARA host's `MusicalContext`
    /// without real-time playback.
    fn sync_musical_context(&self, host: &HostContentScope<'_, '_>) {
        let Some(mc_ref) = host.current_musical_context() else {
            return;
        };

        let mut tempo_points = Vec::new();
        if let Ok(mut reader) = host.musical_context::<Tempo>(mc_ref, None) {
            let count = reader.len();
            let mut raw = Vec::with_capacity(count);
            for i in 0..count {
                if let Ok(ev) = reader.event(i) {
                    raw.push((ev.time_position(), ev.quarter_position()));
                }
            }
            for i in 0..raw.len() {
                let (t0, q0) = raw[i];
                let bpm = if let Some(&(t1, q1)) = raw.get(i + 1) {
                    let dt = t1 - t0;
                    let dq = q1 - q0;
                    if dt > 1e-6 && dq > 0.0 {
                        (dq / dt) * 60.0
                    } else {
                        120.0
                    }
                } else if let Some(prev) = tempo_points.last() {
                    let prev_pt: &TempoPoint = prev;
                    prev_pt.bpm
                } else {
                    120.0
                };
                tempo_points.push(TempoPoint {
                    time_seconds: t0,
                    quarter_position: q0,
                    bpm: bpm.clamp(20.0, 400.0),
                });
            }
        }

        let mut time_signatures = Vec::new();
        if let Ok(mut reader) = host.musical_context::<BarSignatures>(mc_ref, None) {
            for i in 0..reader.len() {
                if let Ok(ev) = reader.event(i) {
                    time_signatures.push(TimeSignaturePoint {
                        quarter_position: ev.position(),
                        numerator: ev.numerator().max(1) as u32,
                        denominator: ev.denominator().max(1) as u32,
                    });
                }
            }
        }

        if !tempo_points.is_empty() || !time_signatures.is_empty() {
            self.shared.write_document(|doc| {
                if !tempo_points.is_empty() {
                    doc.tempo_map.tempo_points = tempo_points;
                }
                if !time_signatures.is_empty() {
                    doc.tempo_map.time_signatures = time_signatures;
                }
                doc.tempo_map.normalize();
            });
        }
    }

    /// Pull all audio samples directly from the ARA host via `HostAudioReader::<f32>`
    /// (zero real-time transfer!) and analyze into pitch-tracked [`soralus_core::NoteBlob`]s.
    fn pull_and_analyze_audio_source(
        &self,
        state: &mut AraAudioSourceState,
        host: &HostContentScope<'_, '_>,
    ) -> Result<(), AraError> {
        let Some(src_ref) = host.current_audio_source() else {
            return Ok(());
        };
        if state.sample_count == 0 || state.channel_count == 0 {
            return Ok(());
        }

        let mut reader = host.audio_reader::<f32>(src_ref, state.channel_count)?;
        let mut channels: Vec<Vec<f32>> =
            vec![vec![0.0_f32; state.sample_count]; state.channel_count];
        let mut chunk_bufs: Vec<Vec<f32>> =
            vec![vec![0.0_f32; HOST_READ_CHUNK_FRAMES]; state.channel_count];

        let mut offset = 0usize;
        while offset < state.sample_count {
            let frames = (state.sample_count - offset).min(HOST_READ_CHUNK_FRAMES);
            let mut slice_refs: Vec<&mut [f32]> =
                chunk_bufs.iter_mut().map(|b| &mut b[..frames]).collect();
            reader.read(offset as i64, &mut slice_refs)?;
            for (ch_dst, ch_src) in channels.iter_mut().zip(chunk_bufs.iter()) {
                ch_dst[offset..offset + frames].copy_from_slice(&ch_src[..frames]);
            }
            offset += frames;
        }

        let mut source_data =
            AudioSourceData::new(state.id, state.name.clone(), state.sample_rate, channels);
        source_data.analysis_status = AnalysisStatus::Analyzing(0.0);

        let algorithm = AlgorithmMode::default();
        let result = analyze_audio_source_full(
            &source_data,
            AnalysisConfig::for_algorithm(algorithm),
            |_| {},
        );
        apply_analysis_result(&mut source_data, algorithm, result);
        state.samples_loaded = true;

        self.shared.write_document(|doc| {
            doc.sources.insert(state.id, source_data);
        });
        self.refresh_status();
        Ok(())
    }
}

impl DocumentLifecycle for SoralusAraModel {
    type Document = String;

    fn create_document(
        &mut self,
        context: &CreateContext,
        properties: DocumentProperties,
    ) -> Result<Self::Document, AraError> {
        self.generation = context.generation();
        let name = properties.name().unwrap_or("ARA Document").to_string();
        self.shared.write_document(|doc| {
            doc.name.clone_from(&name);
        });
        self.shared.set_ara_status(AraStatusSnapshot {
            connected: true,
            document_name: name.clone(),
            roles: AraRoleSummary::default(),
            source_count: 0,
            region_count: 0,
            analysis_progress: 1.0,
        });
        Ok(name)
    }

    fn update_document(
        &mut self,
        document: &mut Self::Document,
        properties: DocumentProperties,
    ) -> Result<(), AraError> {
        if let Some(name) = properties.name() {
            *document = name.to_string();
            self.shared.write_document(|doc| {
                doc.name = name.to_string();
            });
            self.refresh_status();
        }
        Ok(())
    }

    fn end_editing(
        &mut self,
        _document: &mut Self::Document,
        _host: &HostContentScope<'_, '_>,
    ) -> Result<(), AraError> {
        self.refresh_status();
        Ok(())
    }

    fn destroy_document(&mut self, _document: Self::Document) {
        self.shared.set_ara_status(AraStatusSnapshot::default());
    }
}

impl MusicalContexts for SoralusAraModel {
    type MusicalContext = AraMusicalContextState;

    fn create_musical_context(
        &mut self,
        context: &CreateContext,
        _properties: MusicalContextProperties,
        host: &HostContentScope<'_, '_>,
    ) -> Result<Self::MusicalContext, AraError> {
        let id = self.alloc_id(context);
        self.sync_musical_context(host);
        Ok(AraMusicalContextState { id })
    }

    fn update_musical_context(
        &mut self,
        _state: &mut Self::MusicalContext,
        _properties: MusicalContextProperties,
        host: &HostContentScope<'_, '_>,
    ) -> Result<(), AraError> {
        self.sync_musical_context(host);
        Ok(())
    }

    fn update_musical_context_content(
        &mut self,
        _state: &mut Self::MusicalContext,
        _range: Option<ContentTimeRange>,
        _flags: ContentUpdateScopes,
        host: &HostContentScope<'_, '_>,
    ) -> Result<(), AraError> {
        self.sync_musical_context(host);
        Ok(())
    }
}

impl RegionSequences for SoralusAraModel {
    type RegionSequence = AraRegionSequenceState;

    fn create_region_sequence(
        &mut self,
        context: &CreateContext,
        _properties: RegionSequenceProperties,
    ) -> Result<Self::RegionSequence, AraError> {
        Ok(AraRegionSequenceState {
            id: self.alloc_id(context),
        })
    }
}

impl AudioSources for SoralusAraModel {
    type AudioSource = AraAudioSourceState;

    fn create_audio_source(
        &mut self,
        context: &CreateContext,
        properties: AudioSourceProperties,
        _host: &HostContentScope<'_, '_>,
    ) -> Result<Self::AudioSource, AraError> {
        let id = self.alloc_id(context);
        let name = properties
            .name()
            .unwrap_or_else(|| properties.persistent_id())
            .to_string();
        let sample_count = usize::try_from(properties.sample_count()).unwrap_or(0);
        let sample_rate = properties.sample_rate();
        let channel_count = usize::try_from(properties.channel_count())
            .unwrap_or(1)
            .max(1);

        let placeholder = AudioSourceData::new(id, name.clone(), sample_rate, Vec::new());
        self.shared.write_document(|doc| {
            doc.sources.insert(id, placeholder);
        });
        self.last_source_id = Some(id);
        self.refresh_status();

        Ok(AraAudioSourceState {
            id,
            name,
            sample_count,
            sample_rate,
            channel_count,
            samples_loaded: false,
        })
    }

    fn update_audio_source(
        &mut self,
        state: &mut Self::AudioSource,
        properties: AudioSourceProperties,
        _host: &HostContentScope<'_, '_>,
    ) -> Result<(), AraError> {
        if let Some(name) = properties.name() {
            state.name = name.to_string();
        }
        state.sample_count = usize::try_from(properties.sample_count()).unwrap_or(0);
        state.sample_rate = properties.sample_rate();
        state.channel_count = usize::try_from(properties.channel_count())
            .unwrap_or(1)
            .max(1);
        Ok(())
    }

    fn enable_audio_source_samples_access(
        &mut self,
        state: &mut Self::AudioSource,
        enable: bool,
        host: &HostContentScope<'_, '_>,
    ) -> Result<(), AraError> {
        if enable {
            self.pull_and_analyze_audio_source(state, host)?;
        }
        Ok(())
    }

    fn destroy_audio_source(&mut self, state: Self::AudioSource, _host: &HostContentScope<'_, '_>) {
        self.shared.write_document(|doc| {
            doc.sources.remove(&state.id);
        });
        self.refresh_status();
    }
}

impl AudioModifications for SoralusAraModel {
    type AudioModification = AraAudioModificationState;

    fn create_audio_modification(
        &mut self,
        context: &CreateContext,
        properties: AudioModificationProperties,
    ) -> Result<Self::AudioModification, AraError> {
        let id = self.alloc_id(context);
        let source_id = self.last_source_id.unwrap_or(0);
        let name = properties
            .name()
            .unwrap_or_else(|| properties.persistent_id())
            .to_string();
        self.shared.write_document(|doc| {
            doc.modifications.insert(
                id,
                AudioModificationData {
                    id,
                    source_id,
                    name,
                    edits: BTreeMap::new(),
                },
            );
        });
        self.last_modification_id = Some(id);
        Ok(AraAudioModificationState { id, source_id })
    }

    fn clone_audio_modification(
        &mut self,
        context: &CreateContext,
        source: &Self::AudioModification,
        properties: AudioModificationProperties,
    ) -> Result<Self::AudioModification, AraError> {
        let id = self.alloc_id(context);
        let name = properties
            .name()
            .unwrap_or_else(|| properties.persistent_id())
            .to_string();
        self.shared.write_document(|doc| {
            let cloned_edits = doc
                .modifications
                .get(&source.id)
                .map(|m| m.edits.clone())
                .unwrap_or_default();
            doc.modifications.insert(
                id,
                AudioModificationData {
                    id,
                    source_id: source.source_id,
                    name,
                    edits: cloned_edits,
                },
            );
        });
        self.last_modification_id = Some(id);
        Ok(AraAudioModificationState {
            id,
            source_id: source.source_id,
        })
    }

    fn destroy_audio_modification(&mut self, state: Self::AudioModification) {
        self.shared.write_document(|doc| {
            doc.modifications.remove(&state.id);
        });
    }
}

impl PlaybackRegions for SoralusAraModel {
    type PlaybackRegion = AraPlaybackRegionState;

    fn create_playback_region(
        &mut self,
        context: &CreateContext,
        properties: PlaybackRegionProperties,
    ) -> Result<Self::PlaybackRegion, AraError> {
        let id = self.alloc_id(context);
        let modification_id = self.last_modification_id.unwrap_or(0);
        let (start_mod, start_play, dur_play) =
            extract_playback_times(&properties, context.generation())?;

        self.shared.write_document(|doc| {
            doc.regions.insert(
                id,
                PlaybackRegionData {
                    id,
                    modification_id,
                    start_in_playback_seconds: start_play,
                    duration_in_playback_seconds: dur_play,
                    start_in_modification_seconds: start_mod,
                },
            );
        });
        self.refresh_status();

        Ok(AraPlaybackRegionState {
            id,
            modification_id,
        })
    }

    fn update_playback_region(
        &mut self,
        state: &mut Self::PlaybackRegion,
        properties: PlaybackRegionProperties,
    ) -> Result<(), AraError> {
        let (start_mod, start_play, dur_play) =
            extract_playback_times(&properties, self.generation)?;
        self.shared.write_document(|doc| {
            if let Some(r) = doc.regions.get_mut(&state.id) {
                r.start_in_playback_seconds = start_play;
                r.duration_in_playback_seconds = dur_play;
                r.start_in_modification_seconds = start_mod;
            }
        });
        Ok(())
    }

    fn destroy_playback_region(&mut self, state: Self::PlaybackRegion) {
        self.shared.write_document(|doc| {
            doc.regions.remove(&state.id);
        });
        self.refresh_status();
    }
}

/// Extract timing fields from [`PlaybackRegionProperties`] via its validated FFI projection.
#[allow(unsafe_code)]
fn extract_playback_times(
    properties: &PlaybackRegionProperties,
    generation: ApiGeneration,
) -> Result<(f64, f64, f64), AraError> {
    let ffi = properties.as_ffi(generation)?;
    // SAFETY: `ffi.as_ref().as_ptr()` points to a fully initialized pinned
    // `ARAPlaybackRegionProperties` record populated by `as_ffi`.
    let raw = unsafe { *ffi.as_ref().as_ptr() };
    Ok((
        raw.startInModificationTime,
        raw.startInPlaybackTime,
        raw.durationInPlaybackTime,
    ))
}

/// Content provider exposing Soralus's analyzed note blobs back to ARA 2 hosts as `Notes`.
struct SoralusContentProvider {
    shared: Arc<SoralusSharedState>,
}

impl ContentProvider for SoralusContentProvider {
    fn is_content_available(&self, _object: ContentObject, content_type: i32) -> bool {
        content_type == kARAContentTypeNotes as i32
    }

    fn content_grade(&self, _object: ContentObject, content_type: i32) -> ContentGrade {
        if content_type == kARAContentTypeNotes as i32 {
            ContentGrade::DETECTED
        } else {
            ContentGrade::INITIAL
        }
    }

    fn create_content_reader(
        &mut self,
        _object: ContentObject,
        content_type: i32,
        _range: Option<ContentTimeRange>,
    ) -> Result<Option<ContentReaderSnapshot>, AraError> {
        if content_type != kARAContentTypeNotes as i32 {
            return Ok(None);
        }
        let notes: Vec<NoteEvent> = self.shared.read_document(|doc| {
            let mut out = Vec::new();
            for src in doc.sources.values() {
                let sr = src.sample_rate.max(1.0);
                for blob in &src.detected_blobs {
                    if blob.muted {
                        continue;
                    }
                    let midi = blob.effective_midi();
                    let hz = 440.0_f32 * 2.0_f32.powf((midi - 69.0) / 12.0);
                    let pitch = midi.round() as i32;
                    let start = blob.start_sample as f64 / sr;
                    let dur = (blob.duration_samples as f64 / sr).max(0.01);
                    if let Ok(ev) = NoteEvent::new(
                        Some(hz),
                        Some(pitch),
                        blob.rms_level.clamp(0.05, 1.0),
                        start,
                        0.005_f64.min(dur * 0.25),
                        dur,
                        dur,
                    ) {
                        out.push(ev);
                    }
                }
            }
            out
        });
        let snapshot = ContentSnapshot::<Notes>::new(notes)?;
        Ok(Some(snapshot.into_reader(ContentGrade::DETECTED)))
    }
}

struct SoralusAnalysisProvider {
    emitter: AnalysisEmitter,
}

impl AnalysisProvider for SoralusAnalysisProvider {
    fn is_analysis_incomplete(
        &self,
        _source: ara2_bridge::core::RawHandle,
        _content_type: i32,
    ) -> bool {
        false
    }

    fn request_analysis(
        &mut self,
        source: ara2_bridge::core::RawHandle,
        _content_types: &[i32],
    ) -> Result<(), AraError> {
        self.emitter.update(source, 0.0)?;
        self.emitter.update(source, 1.0)?;
        self.emitter.complete(source);
        Ok(())
    }
}

struct SoralusPersistence {
    shared: Arc<SoralusSharedState>,
}

impl Persistence for SoralusPersistence {
    fn restore_document(&mut self, bytes: &[u8]) -> Result<(), AraError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.shared.deserialize_edits(bytes) {
            Ok(())
        } else {
            Err(AraError::InvalidArgument("corrupt Soralus ARA archive"))
        }
    }

    fn store_document(&mut self) -> Result<Vec<u8>, AraError> {
        Ok(self.shared.serialize_edits())
    }
}

impl PartialPersistence for SoralusPersistence {
    fn restore_objects(
        &mut self,
        _filter: &FilterSelection<RestoreFilter>,
        bytes: &[u8],
    ) -> Result<(), AraError> {
        self.restore_document(bytes)
    }

    fn store_objects(
        &mut self,
        _filter: &FilterSelection<StoreFilter>,
    ) -> Result<Vec<u8>, AraError> {
        self.store_document()
    }
}

/// Construct a fully configured `ara2-bridge` [`Plugin<SoralusAraModel>`] backed by `shared`.
///
/// # Errors
/// Returns [`AraError`] if builder validation fails.
pub fn build_soralus_ara_plugin(
    shared: Arc<SoralusSharedState>,
) -> Result<Plugin<SoralusAraModel>, AraError> {
    let model = SoralusAraModel::new(Arc::clone(&shared));
    let mut builder = PluginBuilder::new(model);
    let analysis_emitter = builder.analysis_emitter();
    let update_emitter = builder.update_emitter();
    builder.model_mut().analysis_emitter = Some(analysis_emitter.clone());
    builder.model_mut().update_emitter = Some(update_emitter);

    builder
        .content(SoralusContentProvider {
            shared: Arc::clone(&shared),
        })
        .analysis(SoralusAnalysisProvider {
            emitter: analysis_emitter,
        })
        .partial_persistence(SoralusPersistence { shared })
        .build()
}

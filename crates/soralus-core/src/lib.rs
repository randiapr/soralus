#![forbid(unsafe_code)]

//! Core host-agnostic audio model, tempo map, pure-Rust spectral DSP engine
//! (Melodic, Percussive, and Polyphonic DNA Direct Note Access), lock-free
//! harmonic/formant/residual renderer, and standalone audio decoder for Soralus.

pub mod analysis;
pub mod dsp;
pub mod io;
pub mod model;
pub mod separation;
pub mod shared;
pub mod synth;

pub use analysis::{
    AnalysisConfig, AnalysisResult, analyze_audio_source, analyze_audio_source_full,
    apply_analysis_result,
};
pub use io::{AudioLoadError, load_audio_file};
pub use model::{
    AlgorithmMode, AnalysisStatus, AraRoleSummary, AraStatusSnapshot, AudioModificationData,
    AudioModificationId, AudioSourceData, AudioSourceId, BlobKind, EditTool, HarmonicFrame,
    HarmonicTrack, NoteBlob, NoteBlobEdit, NoteBlobId, NoteSeparation, PitchCorrectionSettings,
    PlaybackRegionData, PlaybackRegionId, RenderBlob, RenderPlan, RenderRegion, SeparationKind,
    SibilanceSpan, SoftTransition, SoralusDocument, TempoMap, TempoPoint, TimeSignaturePoint,
    VocalInputType, midi_to_note_name,
};
pub use shared::{
    AudioCommand, LoadingProgress, SoralusSharedState, TRANSFER_CHUNK_FRAMES, TransferChunk,
};
pub use synth::RenderEngine;

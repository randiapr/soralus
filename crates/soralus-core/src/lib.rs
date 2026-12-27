#![forbid(unsafe_code)]

//! Core host-agnostic audio model, tempo map, YIN pitch-to-blob analyzer,
//! lock-free pitch-shifting renderer, and standalone audio decoder for Soralus.

pub mod analysis;
pub mod io;
pub mod model;
pub mod shared;
pub mod synth;

pub use analysis::{AnalysisConfig, analyze_audio_source};
pub use io::{AudioLoadError, load_audio_file};
pub use model::{
    AnalysisStatus, AraRoleSummary, AraStatusSnapshot, AudioModificationData, AudioModificationId,
    AudioSourceData, AudioSourceId, EditTool, NoteBlob, NoteBlobEdit, NoteBlobId,
    PlaybackRegionData, PlaybackRegionId, RenderBlob, RenderPlan, RenderRegion, SoralusDocument,
    TempoMap, TempoPoint, TimeSignaturePoint, midi_to_note_name,
};
pub use shared::{AudioCommand, SoralusSharedState};
pub use synth::RenderEngine;

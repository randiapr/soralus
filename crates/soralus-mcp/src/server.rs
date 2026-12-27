use crate::scale::{MusicalScale, parse_root_pitch_class, snap_midi_to_scale};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use soralus_core::{
    AudioCommand, AudioModificationId, NoteBlobEdit, NoteBlobId, RenderEngine, SoralusSharedState,
    midi_to_note_name,
};
use std::path::Path;
use std::sync::Arc;

/// AI-enabled MCP server wrapping a live [`SoralusSharedState`] session.
#[derive(Clone)]
pub struct SoralusMcpServer {
    shared: Arc<SoralusSharedState>,
    tool_router: ToolRouter<Self>,
}

// ---------------------------------------------------------------------------
// Tool parameter & output schemas
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LoadAudioFileParams {
    /// Absolute or workspace-relative path to a WAV, FLAC, MP3, OGG, or AIFF file.
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListNoteBlobsParams {
    /// Optional modification ID filter. Omit to return blobs across all modifications.
    pub modification_id: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct EditNoteBlobParams {
    /// Audio modification ID owning the blob.
    pub modification_id: AudioModificationId,
    /// Note blob ID to edit.
    pub blob_id: NoteBlobId,
    /// Pitch shift in semitones (`-24.0..=24.0`). Omit to keep current value.
    pub pitch_offset_semitones: Option<f32>,
    /// Fine pitch offset in cents (`-100.0..=100.0`). Omit to keep current value.
    pub fine_cents: Option<f32>,
    /// Horizontal timing shift in milliseconds (`-2000.0..=2000.0`). Omit to keep current value.
    pub time_offset_ms: Option<f64>,
    /// Gain trim in decibels (`-24.0..=12.0`). Omit to keep current value.
    pub gain_db: Option<f32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AutoTuneParams {
    /// Musical root note (`"C"`, `"C#"`, `"Db"`, ..., `"B"`). Defaults to `"C"`.
    pub root: Option<String>,
    /// Target musical scale. Defaults to `major`.
    pub scale: Option<MusicalScale>,
    /// Correction strength in `0.0..=1.0`. Defaults to `1.0` (hard snap).
    pub strength: Option<f32>,
    /// Optional list of specific blob IDs to tune. Omit to tune all blobs.
    pub blob_ids: Option<Vec<NoteBlobId>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TransposeParams {
    /// Semitone shift to apply (`-24.0..=24.0`).
    pub semitones: f32,
    /// Optional list of specific blob IDs to transpose. Omit to transpose all blobs.
    pub blob_ids: Option<Vec<NoteBlobId>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct QuantizeTimingParams {
    /// Rhythmic grid in beats (e.g. `1.0` = quarter note, `0.5` = eighth, `0.25` = sixteenth).
    pub grid_beats: f64,
    /// Quantize pull strength in `0.0..=1.0`. Defaults to `1.0`.
    pub strength: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetTempoParams {
    /// Tempo in BPM (`20.0..=320.0`).
    pub bpm: f64,
    /// Time signature numerator (default `4`).
    pub numerator: Option<u32>,
    /// Time signature denominator (default `4`).
    pub denominator: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ImportEditsParams {
    /// JSON string previously produced by `export_edits_json` or an ARA 2 archive.
    pub edits_json: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RenderWavParams {
    /// Output `.wav` file path.
    pub output_path: String,
    /// Optional global pitch-center strength (`0.0..=1.0`, default `0.0`).
    pub pitch_center: Option<f32>,
    /// Optional output gain in dB (`-60.0..=12.0`, default `0.0`).
    pub output_gain_db: Option<f32>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SessionInfoOutput {
    pub document_name: String,
    pub ara_connected: bool,
    pub bpm: f64,
    pub time_signature: String,
    pub sample_rate: f64,
    pub source_count: usize,
    pub modification_count: usize,
    pub region_count: usize,
    pub total_note_blobs: usize,
    pub duration_seconds: f64,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct NoteBlobSummary {
    pub modification_id: AudioModificationId,
    pub blob_id: NoteBlobId,
    pub note_name: String,
    pub detected_midi: f32,
    pub effective_midi: f32,
    pub pitch_offset_semitones: f32,
    pub fine_cents: f32,
    pub start_seconds: f64,
    pub duration_seconds: f64,
    pub start_beats: f64,
    pub time_offset_ms: f64,
    pub gain_db: f32,
    pub is_edited: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct NoteBlobListOutput {
    pub count: usize,
    pub blobs: Vec<NoteBlobSummary>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct OperationSummary {
    pub message: String,
    pub modified_count: usize,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EditsJsonOutput {
    pub edits_json: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RenderWavOutput {
    pub output_path: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames_rendered: usize,
    pub duration_seconds: f64,
}

// ---------------------------------------------------------------------------
// MCP Tool Router implementation
// ---------------------------------------------------------------------------

impl SoralusMcpServer {
    #[must_use]
    pub fn new(shared: Arc<SoralusSharedState>) -> Self {
        Self {
            shared,
            tool_router: Self::tool_router(),
        }
    }

    #[must_use]
    pub fn standalone() -> Self {
        Self::new(Arc::new(SoralusSharedState::new()))
    }

    #[must_use]
    pub fn shared(&self) -> Arc<SoralusSharedState> {
        Arc::clone(&self.shared)
    }

    /// Expose registered MCP tools for introspection and testing.
    #[must_use]
    pub fn list_tools(&self) -> Vec<rmcp::model::Tool> {
        self.tool_router.list_all()
    }
}

#[tool_router]
#[allow(clippy::must_use_candidate, clippy::missing_errors_doc)]
impl SoralusMcpServer {
    #[tool(
        name = "get_session_info",
        description = "Inspect the active Soralus session: document name, ARA 2 sync status, tempo, time signature, audio sources, regions, and detected note count."
    )]
    pub fn get_session_info(&self) -> Json<SessionInfoOutput> {
        let ara = self.shared.ara_status();
        let out = self.shared.read_document(|doc| {
            let bpm = doc.tempo_map.bpm_at_seconds(0.0);
            let (num, den) = doc.tempo_map.time_signature_at_beat(0.0);
            let sr = doc
                .sources
                .values()
                .next()
                .map_or_else(|| self.shared.sample_rate(), |s| s.sample_rate);
            let total_blobs: usize = doc.sources.values().map(|s| s.detected_blobs.len()).sum();
            SessionInfoOutput {
                document_name: doc.name.clone(),
                ara_connected: ara.connected,
                bpm,
                time_signature: format!("{num}/{den}"),
                sample_rate: sr,
                source_count: doc.sources.len(),
                modification_count: doc.modifications.len(),
                region_count: doc.regions.len(),
                total_note_blobs: total_blobs,
                duration_seconds: doc.total_duration_seconds(),
            }
        });
        Json(out)
    }

    #[tool(
        name = "load_audio_file",
        description = "Decode and analyze a local audio file (WAV, FLAC, MP3, OGG, AIFF) into editable note blobs using YIN pitch detection."
    )]
    pub fn load_audio_file(
        &self,
        Parameters(LoadAudioFileParams { path }): Parameters<LoadAudioFileParams>,
    ) -> Result<Json<SessionInfoOutput>, McpError> {
        self.shared
            .load_standalone_file(Path::new(&path))
            .map_err(|err| {
                McpError::invalid_params(format!("failed to load audio file: {err}"), None)
            })?;
        Ok(self.get_session_info())
    }

    #[tool(
        name = "load_demo_melody",
        description = "Load Soralus's built-in synthetic 5-note melody (C4-E4-G4-A4-C5) and analyze it into note blobs for immediate testing."
    )]
    pub fn load_demo_melody(&self) -> Json<SessionInfoOutput> {
        self.shared.load_demo_melody();
        self.get_session_info()
    }

    #[tool(
        name = "list_note_blobs",
        description = "List detected and edited note blobs with pitch (MIDI & note name), onset time/beats, timing offset, and gain."
    )]
    pub fn list_note_blobs(
        &self,
        Parameters(ListNoteBlobsParams { modification_id }): Parameters<ListNoteBlobsParams>,
    ) -> Json<NoteBlobListOutput> {
        let blobs = self.shared.read_document(|doc| {
            let mut out = Vec::new();
            for (&mod_id, modification) in &doc.modifications {
                if let Some(filter) = modification_id
                    && filter != mod_id
                {
                    continue;
                }
                let sr = doc
                    .sources
                    .get(&modification.source_id)
                    .map_or(48_000.0, |s| s.sample_rate.max(1.0));
                for blob in doc.effective_blobs_for_modification(mod_id) {
                    let start_sec =
                        (blob.start_sample as i64 + blob.time_offset_samples) as f64 / sr;
                    let dur_sec = blob.duration_samples as f64 / sr;
                    let eff = blob.effective_midi();
                    out.push(NoteBlobSummary {
                        modification_id: mod_id,
                        blob_id: blob.id,
                        note_name: midi_to_note_name(eff),
                        detected_midi: blob.detected_midi,
                        effective_midi: eff,
                        pitch_offset_semitones: blob.pitch_offset_semitones,
                        fine_cents: blob.fine_cents,
                        start_seconds: start_sec,
                        duration_seconds: dur_sec,
                        start_beats: doc.tempo_map.seconds_to_beats(start_sec.max(0.0)),
                        time_offset_ms: blob.time_offset_samples as f64 * 1000.0 / sr,
                        gain_db: blob.gain_db,
                        is_edited: blob.is_edited(),
                    });
                }
            }
            out
        });
        Json(NoteBlobListOutput {
            count: blobs.len(),
            blobs,
        })
    }

    #[tool(
        name = "edit_note_blob",
        description = "Modify an individual note blob's pitch shift (semitones), fine tuning (cents), timing offset (ms), or gain (dB)."
    )]
    pub fn edit_note_blob(
        &self,
        Parameters(params): Parameters<EditNoteBlobParams>,
    ) -> Result<Json<OperationSummary>, McpError> {
        let updated = self.shared.write_document(|doc| {
            let Some(modification) = doc.modifications.get(&params.modification_id) else {
                return Err("unknown modification_id");
            };
            let source_id = modification.source_id;
            let sr = doc
                .sources
                .get(&source_id)
                .map_or(48_000.0, |s| s.sample_rate.max(1.0));
            let Some(mut blob) = doc
                .effective_blobs_for_modification(params.modification_id)
                .into_iter()
                .find(|b| b.id == params.blob_id)
            else {
                return Err("unknown blob_id");
            };

            if let Some(st) = params.pitch_offset_semitones {
                blob.pitch_offset_semitones = st.clamp(-24.0, 24.0);
            }
            if let Some(cents) = params.fine_cents {
                blob.fine_cents = cents.clamp(-100.0, 100.0);
            }
            if let Some(ms) = params.time_offset_ms {
                blob.time_offset_samples = (ms.clamp(-2000.0, 2000.0) * sr / 1000.0).round() as i64;
            }
            if let Some(db) = params.gain_db {
                blob.gain_db = db.clamp(-24.0, 12.0);
            }

            if let Some(m) = doc.modifications.get_mut(&params.modification_id) {
                m.edits.insert(
                    blob.id,
                    NoteBlobEdit {
                        blob_id: blob.id,
                        pitch_offset_semitones: blob.pitch_offset_semitones,
                        fine_cents: blob.fine_cents,
                        time_offset_samples: blob.time_offset_samples,
                        gain_db: blob.gain_db,
                    },
                );
            }
            Ok(midi_to_note_name(blob.effective_midi()))
        });

        let note_name = updated.map_err(|msg| McpError::invalid_params(msg.to_string(), None))?;
        Ok(Json(OperationSummary {
            message: format!("Updated blob {} to {note_name}", params.blob_id),
            modified_count: 1,
        }))
    }

    #[tool(
        name = "auto_tune_to_scale",
        description = "Snap detected note blobs into a musical key and scale (e.g. C major, A natural_minor, pentatonic_minor) with configurable correction strength."
    )]
    pub fn auto_tune_to_scale(
        &self,
        Parameters(params): Parameters<AutoTuneParams>,
    ) -> Result<Json<OperationSummary>, McpError> {
        let root_name = params.root.unwrap_or_else(|| "C".to_string());
        let Some(root_pc) = parse_root_pitch_class(&root_name) else {
            return Err(McpError::invalid_params(
                format!("unrecognized root note '{root_name}' (use C, C#, Db, ..., B)"),
                None,
            ));
        };
        let scale = params.scale.unwrap_or(MusicalScale::Major);
        let strength = params.strength.unwrap_or(1.0).clamp(0.0, 1.0);
        let filter = params.blob_ids;

        let count = self.shared.write_document(|doc| {
            let mod_ids: Vec<AudioModificationId> = doc.modifications.keys().copied().collect();
            let mut tuned = 0usize;
            for mod_id in mod_ids {
                let blobs = doc.effective_blobs_for_modification(mod_id);
                let Some(m) = doc.modifications.get_mut(&mod_id) else {
                    continue;
                };
                for blob in blobs {
                    if let Some(ids) = &filter
                        && !ids.contains(&blob.id)
                    {
                        continue;
                    }
                    let target =
                        snap_midi_to_scale(blob.effective_midi(), root_pc, scale, strength);
                    let total_delta = target - blob.detected_midi;
                    let semitones = total_delta.trunc().clamp(-24.0, 24.0);
                    let fine_cents = ((total_delta - semitones) * 100.0).clamp(-100.0, 100.0);
                    m.edits.insert(
                        blob.id,
                        NoteBlobEdit {
                            blob_id: blob.id,
                            pitch_offset_semitones: semitones,
                            fine_cents,
                            time_offset_samples: blob.time_offset_samples,
                            gain_db: blob.gain_db,
                        },
                    );
                    tuned += 1;
                }
            }
            tuned
        });

        Ok(Json(OperationSummary {
            message: format!(
                "Auto-tuned {count} note blob(s) to {root_name} {scale:?} at {:.0}% strength",
                strength * 100.0
            ),
            modified_count: count,
        }))
    }

    #[tool(
        name = "transpose_notes",
        description = "Transpose all or selected note blobs by a semitone interval (e.g. +2, -5, +12)."
    )]
    pub fn transpose_notes(
        &self,
        Parameters(TransposeParams {
            semitones,
            blob_ids,
        }): Parameters<TransposeParams>,
    ) -> Json<OperationSummary> {
        let delta = semitones.clamp(-24.0, 24.0);
        let count = self.shared.write_document(|doc| {
            let mod_ids: Vec<AudioModificationId> = doc.modifications.keys().copied().collect();
            let mut moved = 0usize;
            for mod_id in mod_ids {
                let blobs = doc.effective_blobs_for_modification(mod_id);
                let Some(m) = doc.modifications.get_mut(&mod_id) else {
                    continue;
                };
                for blob in blobs {
                    if let Some(ids) = &blob_ids
                        && !ids.contains(&blob.id)
                    {
                        continue;
                    }
                    let new_offset = (blob.pitch_offset_semitones + delta).clamp(-24.0, 24.0);
                    m.edits.insert(
                        blob.id,
                        NoteBlobEdit {
                            blob_id: blob.id,
                            pitch_offset_semitones: new_offset,
                            fine_cents: blob.fine_cents,
                            time_offset_samples: blob.time_offset_samples,
                            gain_db: blob.gain_db,
                        },
                    );
                    moved += 1;
                }
            }
            moved
        });

        Json(OperationSummary {
            message: format!("Transposed {count} note blob(s) by {delta:+.2} semitones"),
            modified_count: count,
        })
    }

    #[tool(
        name = "quantize_timing",
        description = "Quantize note blob onsets onto the session TempoMap beat grid (e.g. grid_beats=0.5 for 8th notes, 0.25 for 16th notes)."
    )]
    pub fn quantize_timing(
        &self,
        Parameters(QuantizeTimingParams {
            grid_beats,
            strength,
        }): Parameters<QuantizeTimingParams>,
    ) -> Result<Json<OperationSummary>, McpError> {
        if !grid_beats.is_finite() || grid_beats <= 0.0 {
            return Err(McpError::invalid_params(
                "grid_beats must be a positive finite number".to_string(),
                None,
            ));
        }
        let pull = strength.unwrap_or(1.0).clamp(0.0, 1.0);
        let count = self.shared.write_document(|doc| {
            let tempo_map = doc.tempo_map.clone();
            let mod_ids: Vec<AudioModificationId> = doc.modifications.keys().copied().collect();
            let mut quantized = 0usize;
            for mod_id in mod_ids {
                let blobs = doc.effective_blobs_for_modification(mod_id);
                let sr = doc
                    .modifications
                    .get(&mod_id)
                    .and_then(|m| doc.sources.get(&m.source_id))
                    .map_or(48_000.0, |s| s.sample_rate.max(1.0));
                let Some(m) = doc.modifications.get_mut(&mod_id) else {
                    continue;
                };
                for blob in blobs {
                    let orig_sec = blob.start_sample as f64 / sr;
                    let orig_beats = tempo_map.seconds_to_beats(orig_sec);
                    let snapped_beats = (orig_beats / grid_beats).round() * grid_beats;
                    let target_beats = orig_beats + (snapped_beats - orig_beats) * pull;
                    let target_samples =
                        tempo_map.beats_to_samples(target_beats, sr).round() as i64;
                    let offset = target_samples - blob.start_sample as i64;
                    m.edits.insert(
                        blob.id,
                        NoteBlobEdit {
                            blob_id: blob.id,
                            pitch_offset_semitones: blob.pitch_offset_semitones,
                            fine_cents: blob.fine_cents,
                            time_offset_samples: offset,
                            gain_db: blob.gain_db,
                        },
                    );
                    quantized += 1;
                }
            }
            quantized
        });

        Ok(Json(OperationSummary {
            message: format!(
                "Quantized {count} note blob(s) to {grid_beats}-beat grid at {:.0}% strength",
                pull * 100.0
            ),
            modified_count: count,
        }))
    }

    #[tool(
        name = "set_tempo",
        description = "Set the standalone session BPM and time signature."
    )]
    pub fn set_tempo(
        &self,
        Parameters(SetTempoParams {
            bpm,
            numerator,
            denominator,
        }): Parameters<SetTempoParams>,
    ) -> Json<SessionInfoOutput> {
        self.shared
            .set_standalone_tempo(bpm, numerator.unwrap_or(4), denominator.unwrap_or(4));
        self.get_session_info()
    }

    #[tool(
        name = "reset_all_edits",
        description = "Reset all pitch, fine-tuning, timing, and gain edits across the current session."
    )]
    pub fn reset_all_edits(&self) -> Json<OperationSummary> {
        self.shared.reset_all_edits();
        Json(OperationSummary {
            message: "Reset all note blob edits".to_string(),
            modified_count: 0,
        })
    }

    #[tool(
        name = "export_edits_json",
        description = "Export current note-blob edits as portable JSON (same schema used by Soralus ARA 2 archives)."
    )]
    pub fn export_edits_json(&self) -> Json<EditsJsonOutput> {
        let bytes = self.shared.serialize_edits();
        let edits_json = String::from_utf8(bytes).unwrap_or_else(|_| "{}".to_string());
        Json(EditsJsonOutput { edits_json })
    }

    #[tool(
        name = "import_edits_json",
        description = "Restore note-blob edits from a JSON string exported by export_edits_json."
    )]
    pub fn import_edits_json(
        &self,
        Parameters(ImportEditsParams { edits_json }): Parameters<ImportEditsParams>,
    ) -> Result<Json<OperationSummary>, McpError> {
        if !self.shared.deserialize_edits(edits_json.as_bytes()) {
            return Err(McpError::invalid_params(
                "invalid Soralus edits JSON payload".to_string(),
                None,
            ));
        }
        Ok(Json(OperationSummary {
            message: "Restored note blob edits from JSON".to_string(),
            modified_count: 1,
        }))
    }

    #[tool(
        name = "render_wav",
        description = "Offline-render the current pitch/timing/gain edited audio timeline through Soralus's RenderEngine to a stereo 32-bit float WAV file."
    )]
    pub fn render_wav(
        &self,
        Parameters(params): Parameters<RenderWavParams>,
    ) -> Result<Json<RenderWavOutput>, McpError> {
        let (plan, sample_rate, channels) = self.shared.read_document(|doc| {
            let sr = doc
                .sources
                .values()
                .next()
                .map_or(48_000.0, |s| s.sample_rate.max(1.0));
            let ch = doc
                .sources
                .values()
                .next()
                .map_or(2, |s| s.num_channels().clamp(1, 2));
            (doc.build_render_plan(), sr, ch)
        });

        let total_frames = (plan.total_duration_seconds * sample_rate).ceil() as usize;
        if total_frames == 0 {
            return Err(McpError::invalid_params(
                "no audio regions loaded to render".to_string(),
                None,
            ));
        }

        let pitch_center = params.pitch_center.unwrap_or(0.0).clamp(0.0, 1.0);
        let gain_linear =
            10.0_f32.powf(params.output_gain_db.unwrap_or(0.0).clamp(-60.0, 12.0) / 20.0);

        let mut engine = RenderEngine::new(sample_rate);
        engine.set_plan(plan);
        engine.apply_command(AudioCommand::StandaloneSetLoop {
            enabled: false,
            start_samples: 0,
            end_samples: total_frames as i64,
        });
        engine.apply_command(AudioCommand::StandalonePlay);

        let spec = hound::WavSpec {
            channels: channels as u16,
            sample_rate: sample_rate.round() as u32,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&params.output_path, spec).map_err(|err| {
            McpError::internal_error(format!("failed to create WAV file: {err}"), None)
        })?;

        for frame in 0..total_frames {
            for ch in 0..channels {
                let sample = engine.render_sample(
                    false,
                    0,
                    frame,
                    ch,
                    ch + 1 == channels,
                    0.0,
                    pitch_center,
                    gain_linear,
                );
                writer.write_sample(sample).map_err(|err| {
                    McpError::internal_error(format!("failed writing WAV sample: {err}"), None)
                })?;
            }
        }
        writer.finalize().map_err(|err| {
            McpError::internal_error(format!("failed finalizing WAV file: {err}"), None)
        })?;

        Ok(Json(RenderWavOutput {
            output_path: params.output_path,
            sample_rate: spec.sample_rate,
            channels: spec.channels,
            frames_rendered: total_frames,
            duration_seconds: total_frames as f64 / sample_rate,
        }))
    }
}

#[allow(clippy::unused_async_trait_impl)]
#[tool_handler]
impl ServerHandler for SoralusMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("soralus-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Soralus AI-enabled MCP server for note-based audio editing: load audio or demo melodies, \
                 inspect detected note blobs, auto-tune to musical scales, transpose, quantize timing to \
                 the TempoMap, export/import ARA-compatible edits, and render processed WAV files.",
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_all_mcp_tools_with_valid_schemas() {
        let server = SoralusMcpServer::standalone();
        let tools = server.list_tools();
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        for expected in [
            "get_session_info",
            "load_audio_file",
            "load_demo_melody",
            "list_note_blobs",
            "edit_note_blob",
            "auto_tune_to_scale",
            "transpose_notes",
            "quantize_timing",
            "set_tempo",
            "reset_all_edits",
            "export_edits_json",
            "import_edits_json",
            "render_wav",
        ] {
            assert!(
                names.contains(&expected),
                "missing expected MCP tool '{expected}' in {names:?}"
            );
        }
        assert_eq!(server.get_info().server_info.name, "soralus-mcp");
    }

    #[test]
    fn ai_workflow_auto_tune_transpose_quantize_and_render_wav() {
        let server = SoralusMcpServer::standalone();
        let info = server.load_demo_melody().0;
        assert_eq!(info.total_note_blobs, 5);

        let listed = server
            .list_note_blobs(Parameters(ListNoteBlobsParams {
                modification_id: None,
            }))
            .0;
        assert_eq!(listed.count, 5);

        // Snap into C major pentatonic, transpose up +2 semitones, quantize to 8th-note grid.
        let tuned = server
            .auto_tune_to_scale(Parameters(AutoTuneParams {
                root: Some("C".to_string()),
                scale: Some(MusicalScale::PentatonicMajor),
                strength: Some(1.0),
                blob_ids: None,
            }))
            .expect("auto tune")
            .0;
        assert_eq!(tuned.modified_count, 5);

        let transposed = server
            .transpose_notes(Parameters(TransposeParams {
                semitones: 2.0,
                blob_ids: None,
            }))
            .0;
        assert_eq!(transposed.modified_count, 5);

        let quantized = server
            .quantize_timing(Parameters(QuantizeTimingParams {
                grid_beats: 0.5,
                strength: Some(1.0),
            }))
            .expect("quantize")
            .0;
        assert_eq!(quantized.modified_count, 5);

        // Export -> reset -> import round-trip.
        let exported = server.export_edits_json().0;
        server.reset_all_edits();
        server
            .import_edits_json(Parameters(ImportEditsParams {
                edits_json: exported.edits_json,
            }))
            .expect("import edits");

        // Offline render edited audio to a temporary WAV file and verify audible output.
        let out_wav = std::env::temp_dir().join("soralus_mcp_test_render.wav");
        let rendered = server
            .render_wav(Parameters(RenderWavParams {
                output_path: out_wav.to_string_lossy().into_owned(),
                pitch_center: Some(0.5),
                output_gain_db: Some(0.0),
            }))
            .expect("render wav")
            .0;
        assert!(rendered.frames_rendered > 10_000);
        assert_eq!(rendered.channels, 2);
        let reader = hound::WavReader::open(&out_wav).expect("open rendered wav");
        let max_amp = reader
            .into_samples::<f32>()
            .filter_map(Result::ok)
            .fold(0.0_f32, |acc, s| acc.max(s.abs()));
        let _ = std::fs::remove_file(&out_wav);
        assert!(max_amp > 0.05, "expected audible WAV output, got {max_amp}");
    }

    #[test]
    fn mcp_error_paths_and_targeted_edits_work_cleanly() {
        let server = SoralusMcpServer::standalone();

        // Rendering an empty session returns an invalid_params error.
        assert!(
            server
                .render_wav(Parameters(RenderWavParams {
                    output_path: "/tmp/soralus_unused.wav".to_string(),
                    pitch_center: None,
                    output_gain_db: None,
                }))
                .is_err()
        );

        // Invalid root note & non-positive quantize grid fail cleanly.
        assert!(
            server
                .auto_tune_to_scale(Parameters(AutoTuneParams {
                    root: Some("H#".to_string()),
                    scale: None,
                    strength: None,
                    blob_ids: None,
                }))
                .is_err()
        );
        assert!(
            server
                .quantize_timing(Parameters(QuantizeTimingParams {
                    grid_beats: 0.0,
                    strength: None,
                }))
                .is_err()
        );
        assert!(
            server
                .import_edits_json(Parameters(ImportEditsParams {
                    edits_json: "{invalid".to_string(),
                }))
                .is_err()
        );

        // Load demo, set tempo, and edit a single blob + verify unknown IDs return errors.
        server.load_demo_melody();
        let tempo_info = server
            .set_tempo(Parameters(SetTempoParams {
                bpm: 136.0,
                numerator: Some(6),
                denominator: Some(8),
            }))
            .0;
        assert!((tempo_info.bpm - 136.0).abs() < 1e-6);
        assert_eq!(tempo_info.time_signature, "6/8");

        let mod_id = server
            .list_note_blobs(Parameters(ListNoteBlobsParams {
                modification_id: None,
            }))
            .0
            .blobs[0]
            .modification_id;

        let edited = server
            .edit_note_blob(Parameters(EditNoteBlobParams {
                modification_id: mod_id,
                blob_id: 2,
                pitch_offset_semitones: Some(5.0),
                fine_cents: Some(-10.0),
                time_offset_ms: Some(25.0),
                gain_db: Some(-3.0),
            }))
            .expect("edit blob 2")
            .0;
        assert_eq!(edited.modified_count, 1);

        // Unknown modification / blob returns Err.
        assert!(
            server
                .edit_note_blob(Parameters(EditNoteBlobParams {
                    modification_id: 9999,
                    blob_id: 1,
                    pitch_offset_semitones: Some(1.0),
                    fine_cents: None,
                    time_offset_ms: None,
                    gain_db: None,
                }))
                .is_err()
        );
        assert!(
            server
                .edit_note_blob(Parameters(EditNoteBlobParams {
                    modification_id: mod_id,
                    blob_id: 9999,
                    pitch_offset_semitones: Some(1.0),
                    fine_cents: None,
                    time_offset_ms: None,
                    gain_db: None,
                }))
                .is_err()
        );
    }

    #[test]
    fn mcp_load_audio_file_decodes_and_analyzes_wav() {
        let wav_path = std::env::temp_dir().join("soralus_mcp_load_test.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&wav_path, spec).expect("create wav");
        for i in 0..24_000 {
            let s = 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin();
            writer.write_sample((s * 20_000.0) as i16).expect("write");
        }
        writer.finalize().expect("finalize");

        let server = SoralusMcpServer::standalone();
        let info = server
            .load_audio_file(Parameters(LoadAudioFileParams {
                path: wav_path.to_string_lossy().into_owned(),
            }))
            .expect("load wav via MCP")
            .0;
        let _ = std::fs::remove_file(&wav_path);

        assert_eq!(info.source_count, 1);
        assert_eq!(info.total_note_blobs, 1);
    }
}

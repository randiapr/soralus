#![forbid(unsafe_code)]

//! Interactive `egui 0.37` piano-roll note-blob editor for Soralus.
//!
//! Renders identically inside `truce-standalone` and DAW plugin windows
//! (VST3, AU v2, AAX, CLAP) via `truce-egui`.

mod inspector;
mod piano_roll;
mod ruler;

use egui::{Color32, RichText, Stroke, Vec2};
use soralus_core::{AudioCommand, AudioModificationId, EditTool, NoteBlobId, SoralusSharedState};
use std::sync::{Arc, Mutex};
use truce_core::editor::{PluginContext, PluginContextReadF32};
use truce_egui::EditorUi;
use truce_egui::widgets::{level_meter, param_knob};
use truce_params::Params;

/// Default initial editor window size `(width, height)` in logical points.
pub const DEFAULT_EDITOR_SIZE: (u32, u32) = (1180, 700);
/// Minimum editor window size `(width, height)` in logical points guaranteed
/// to display all toolbar and inspector controls without overlap or clipping.
pub const MIN_EDITOR_SIZE: (u32, u32) = (960, 520);
/// Maximum editor window size `(width, height)` in logical points.
pub const MAX_EDITOR_SIZE: (u32, u32) = (2560, 1600);

/// Height of the top studio toolbar in logical points.
/// Sized to fit two compact control rows on the left alongside full-height
/// `truce_egui::widgets::param_knob` controls (`82px` tall) and stereo meter on the right.
const TOOLBAR_HEIGHT: f32 = 100.0;
const TOOLBAR_PAD_X: i8 = 12;
const TOOLBAR_PAD_Y: i8 = 6;
/// Width reserved for the right-hand master strip (`Center` knob + `Out` knob + stereo meter).
const MASTER_STRIP_WIDTH: f32 = 160.0;
const MASTER_STRIP_GAP: f32 = 12.0;

/// Bridge trait implemented by `SoralusParams` so `soralus-ui` stays decoupled
/// from the plugin crate's concrete parameter struct.
pub trait SoralusParamsBridge: Params {
    fn shared_state(&self) -> &Arc<SoralusSharedState>;
    fn output_gain_param_id() -> u32;
    fn pitch_correction_param_id() -> u32;
    fn bypass_param_id() -> u32;
    fn meter_left_id() -> u32;
    fn meter_right_id() -> u32;
}

/// Studio color palette shared across canvas, ruler, and inspector.
pub(crate) struct Palette;

impl Palette {
    pub const BG_DARK: Color32 = Color32::from_rgb(18, 20, 26);
    pub const BG_PANEL: Color32 = Color32::from_rgb(24, 27, 35);
    pub const BG_LANE_WHITE: Color32 = Color32::from_rgb(28, 31, 40);
    pub const BG_LANE_BLACK: Color32 = Color32::from_rgb(21, 24, 31);
    pub const GRID_BAR: Color32 = Color32::from_rgb(64, 70, 86);
    pub const GRID_BEAT: Color32 = Color32::from_rgb(42, 46, 58);
    pub const ACCENT_ORANGE: Color32 = Color32::from_rgb(238, 146, 62);
    pub const ACCENT_CYAN: Color32 = Color32::from_rgb(66, 204, 214);
    pub const ACCENT_GREEN: Color32 = Color32::from_rgb(72, 208, 128);
    pub const PLAYHEAD: Color32 = Color32::from_rgb(255, 92, 92);
    pub const WAVEFORM: Color32 = Color32::from_rgba_premultiplied(110, 128, 165, 58);
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(152, 160, 178);
    pub const BORDER: Color32 = Color32::from_rgb(48, 53, 66);
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct ToolbarLayoutMetrics {
    row1_content_right: f32,
    row2_content_right: f32,
    left_col_right: f32,
    master_col_left: f32,
    master_col_right: f32,
    master_content_bottom: f32,
    panel_inner_right: f32,
    panel_inner_bottom: f32,
}

/// View & interaction state owned by the editor instance.
pub struct SoralusEditorUi {
    pub(crate) tool: EditTool,
    pub(crate) snap_semitone: bool,
    pub(crate) loop_enabled: bool,
    /// Horizontal pixels per second on the timeline.
    pub(crate) px_per_second: f32,
    /// Horizontal scroll offset in seconds.
    pub(crate) scroll_seconds: f64,
    /// Vertical pixels per semitone on the piano roll.
    pub(crate) px_per_semitone: f32,
    /// Top-most visible MIDI note (e.g., 84 = C6).
    pub(crate) top_midi: f32,
    /// Currently selected `(modification_id, blob_id)`.
    pub(crate) selected: Option<(AudioModificationId, NoteBlobId)>,
    /// Active drag interaction state for smooth delta accumulation.
    pub(crate) drag_origin: Option<DragOrigin>,
    /// Standalone BPM editor value.
    pub(crate) standalone_bpm: f64,
    /// Last async file-open error or status message.
    pub(crate) status_banner: Arc<Mutex<Option<String>>>,
    #[cfg(test)]
    last_toolbar_metrics: Option<ToolbarLayoutMetrics>,
    #[cfg(test)]
    last_inspector_metrics: Option<inspector::InspectorLayoutMetrics>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DragOrigin {
    pub mod_id: AudioModificationId,
    pub blob_id: NoteBlobId,
    pub start_pitch_offset: f32,
    pub start_fine_cents: f32,
    pub start_time_offset: i64,
    pub start_gain_db: f32,
    pub start_pointer: egui::Pos2,
}

impl Default for SoralusEditorUi {
    fn default() -> Self {
        Self::new()
    }
}

impl SoralusEditorUi {
    #[must_use]
    pub fn new() -> Self {
        Self {
            tool: EditTool::Pitch,
            snap_semitone: true,
            loop_enabled: true,
            px_per_second: 180.0,
            scroll_seconds: 0.0,
            px_per_semitone: 22.0,
            top_midi: 81.0, // A5 at top -> shows C3..A5 comfortably
            selected: None,
            drag_origin: None,
            standalone_bpm: 120.0,
            status_banner: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            last_toolbar_metrics: None,
            #[cfg(test)]
            last_inspector_metrics: None,
        }
    }

    fn spawn_file_open_dialog(&self, shared: Arc<SoralusSharedState>) {
        let banner = Arc::clone(&self.status_banner);
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Open Audio File in Soralus")
                .add_filter("Audio Files", &["wav", "flac", "mp3", "ogg", "aiff", "aif"])
                .pick_file();
            if let Some(path) = picked {
                match shared.load_standalone_file(&path) {
                    Ok(_) => {
                        if let Ok(mut b) = banner.lock() {
                            *b = Some(format!(
                                "Loaded {}",
                                path.file_name().and_then(|n| n.to_str()).unwrap_or("audio")
                            ));
                        }
                    }
                    Err(err) => {
                        log::error!("soralus-ui: failed to load {}: {err}", path.display());
                        if let Ok(mut b) = banner.lock() {
                            *b = Some(format!("Load error: {err}"));
                        }
                    }
                }
            }
        });
    }
}

impl<P: SoralusParamsBridge + 'static> EditorUi<P> for SoralusEditorUi {
    #[allow(clippy::too_many_lines)]
    fn ui(&mut self, ui: &mut egui::Ui, state: &PluginContext<P>) {
        let shared = Arc::clone(state.params().shared_state());
        // Ensure any ARA-side document edits reach this instance's audio thread promptly.
        shared.sync_render_plan_if_stale();

        let ara = shared.ara_status();
        let pitch_center =
            (state.get_param(P::pitch_correction_param_id()) / 100.0).clamp(0.0, 1.0);

        // --- Top studio toolbar (2-row left controls + full-height right master strip) ---
        egui::Panel::top("soralus_toolbar")
            .exact_size(TOOLBAR_HEIGHT)
            .frame(
                egui::Frame::NONE
                    .fill(Palette::BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(TOOLBAR_PAD_X, TOOLBAR_PAD_Y))
                    .stroke(Stroke::new(1.0, Palette::BORDER)),
            )
            .show(ui, |ui| {
                let inner_rect = ui.max_rect();
                let inner_h = inner_rect.height().max(82.0);
                let total_w = inner_rect.width().max(0.0);
                let master_w = MASTER_STRIP_WIDTH.min(total_w);
                let divider_gap = MASTER_STRIP_GAP;
                let left_w = (total_w - master_w - divider_gap).max(0.0);

                let left_rect =
                    egui::Rect::from_min_size(inner_rect.min, Vec2::new(left_w, inner_h));
                let master_rect = egui::Rect::from_min_max(
                    egui::pos2(inner_rect.right() - master_w, inner_rect.top()),
                    egui::pos2(inner_rect.right(), inner_rect.top() + inner_h),
                );

                // Subtle vertical divider between left controls and right master strip
                let divider_x = f32::midpoint(left_rect.right(), master_rect.left());
                ui.painter().line_segment(
                    [
                        egui::pos2(divider_x, inner_rect.top() + 4.0),
                        egui::pos2(divider_x, inner_rect.bottom() - 4.0),
                    ],
                    Stroke::new(1.0, Palette::BORDER),
                );

                // Left 2-row controls column (hard-pinned to `left_rect`)
                let left_resp = ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(left_rect)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    |ui| {
                        ui.set_clip_rect(left_rect.intersect(ui.clip_rect()));
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);

                        // Row 1: Brand, ARA status badge, and Standalone file/transport controls
                        let row1 = ui.allocate_ui_with_layout(
                            Vec2::new(left_w, 40.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);

                                ui.label(
                                    RichText::new("SORALUS")
                                        .size(16.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );

                                if ara.connected {
                                    let role_tag = format!(
                                        "● ARA 2 ({}{}{})",
                                        if ara.roles.playback_renderer {
                                            "PB "
                                        } else {
                                            ""
                                        },
                                        if ara.roles.editor_renderer { "ER " } else { "" },
                                        if ara.roles.editor_view { "EV" } else { "" }
                                    );
                                    egui::Frame::NONE
                                        .fill(Color32::from_rgba_unmultiplied(72, 208, 128, 30))
                                        .stroke(Stroke::new(1.0, Palette::ACCENT_GREEN))
                                        .corner_radius(4.0)
                                        .inner_margin(egui::Margin::symmetric(6, 2))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(role_tag.trim())
                                                    .size(11.0)
                                                    .color(Palette::ACCENT_GREEN)
                                                    .strong(),
                                            );
                                        });
                                } else {
                                    egui::Frame::NONE
                                        .fill(Color32::from_rgba_unmultiplied(238, 146, 62, 24))
                                        .stroke(Stroke::new(1.0, Palette::ACCENT_ORANGE))
                                        .corner_radius(4.0)
                                        .inner_margin(egui::Margin::symmetric(6, 2))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new("○ STANDALONE / INSERT")
                                                    .size(11.0)
                                                    .color(Palette::ACCENT_ORANGE)
                                                    .strong(),
                                            );
                                        });
                                }

                                if !ara.connected {
                                    ui.separator();

                                    if ui.button("Open Audio...").clicked() {
                                        self.spawn_file_open_dialog(Arc::clone(&shared));
                                    }
                                    if ui
                                        .button("Demo")
                                        .on_hover_text("Load synthetic melody")
                                        .clicked()
                                    {
                                        shared.load_demo_melody();
                                    }

                                    let playing = shared.is_standalone_playing();
                                    if ui
                                        .button(if playing { "■ Stop" } else { "▶ Play" })
                                        .clicked()
                                    {
                                        if playing {
                                            shared.send_audio_command(AudioCommand::StandaloneStop);
                                        } else {
                                            shared.send_audio_command(AudioCommand::StandalonePlay);
                                        }
                                    }

                                    if ui.checkbox(&mut self.loop_enabled, "Loop").changed() {
                                        let end = shared.read_document(|d| {
                                            (d.total_duration_seconds() * shared.sample_rate())
                                                .round()
                                                as i64
                                        });
                                        shared.send_audio_command(
                                            AudioCommand::StandaloneSetLoop {
                                                enabled: self.loop_enabled,
                                                start_samples: 0,
                                                end_samples: end,
                                            },
                                        );
                                    }

                                    let bpm_resp = ui.add(
                                        egui::DragValue::new(&mut self.standalone_bpm)
                                            .range(40.0..=240.0)
                                            .speed(0.5)
                                            .suffix(" BPM"),
                                    );
                                    if bpm_resp.changed() {
                                        shared.set_standalone_tempo(self.standalone_bpm, 4, 4);
                                    }
                                }

                                ui.min_rect().right()
                            },
                        );

                        // Row 2: Edit tools, snap toggle, and reset action
                        let row2 = ui.allocate_ui_with_layout(
                            Vec2::new(left_w, 34.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);

                                ui.label(
                                    RichText::new("Tools").size(11.0).color(Palette::TEXT_MUTED),
                                );
                                ui.selectable_value(&mut self.tool, EditTool::Pitch, "Pitch");
                                ui.selectable_value(&mut self.tool, EditTool::Timing, "Timing");
                                ui.selectable_value(&mut self.tool, EditTool::Gain, "Gain");
                                ui.separator();
                                ui.checkbox(&mut self.snap_semitone, "Snap");
                                ui.separator();

                                if ui
                                    .button("Reset")
                                    .on_hover_text("Reset all note blob edits")
                                    .clicked()
                                {
                                    shared.reset_all_edits();
                                }

                                ui.min_rect().right()
                            },
                        );

                        (row1.inner, row2.inner)
                    },
                );

                // Right full-height master strip: Center knob, Out knob, stereo meter
                let master_resp = ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(master_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(master_rect.intersect(ui.clip_rect()));
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                        let center_r =
                            param_knob(ui, state, P::pitch_correction_param_id(), "Center");
                        let out_r = param_knob(ui, state, P::output_gain_param_id(), "Out");
                        let meter_r = level_meter(
                            ui,
                            state,
                            &[P::meter_left_id(), P::meter_right_id()],
                            72.0,
                        );
                        let _ = P::bypass_param_id();
                        center_r
                            .rect
                            .bottom()
                            .max(out_r.rect.bottom())
                            .max(meter_r.rect.bottom())
                    },
                );

                #[cfg(test)]
                {
                    let (row1_content_right, row2_content_right) = left_resp.inner;
                    self.last_toolbar_metrics = Some(ToolbarLayoutMetrics {
                        row1_content_right,
                        row2_content_right,
                        left_col_right: left_rect.right(),
                        master_col_left: master_rect.left(),
                        master_col_right: master_resp.response.rect.right(),
                        master_content_bottom: master_resp.inner,
                        panel_inner_right: inner_rect.right(),
                        panel_inner_bottom: inner_rect.bottom(),
                    });
                }
                #[cfg(not(test))]
                let _ = (left_resp, master_resp);
            });

        // --- Bottom inspector & ARA diagnostics bar ---
        egui::Panel::bottom("soralus_inspector")
            .exact_size(42.0)
            .frame(
                egui::Frame::NONE
                    .fill(Palette::BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .stroke(Stroke::new(1.0, Palette::BORDER)),
            )
            .show(ui, |ui| {
                let metrics = inspector::draw_inspector_bar(self, ui, &shared, &ara, pitch_center);
                #[cfg(test)]
                {
                    self.last_inspector_metrics = Some(metrics);
                }
                #[cfg(not(test))]
                let _ = metrics;
            });

        // --- Main workspace: Ruler + Piano Roll Blob Canvas ---
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Palette::BG_DARK))
            .show(ui, |ui| {
                ruler::draw_tempo_ruler(self, ui, &shared);
                piano_roll::draw_piano_roll(self, ui, &shared, pitch_center);
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soralus_core::{AraRoleSummary, AraStatusSnapshot};
    use truce::prelude::{BoolParam, FloatParam, MeterSlot, Params as DeriveParams};
    use truce_core::editor::EditorBridge;

    #[derive(DeriveParams)]
    struct TestUiParams {
        #[param(name = "Out", range = "linear(-60, 12)", default = 0.0, unit = "dB")]
        output_gain: FloatParam,
        #[param(name = "Center", range = "linear(0, 100)", default = 0.0, unit = "%")]
        pitch_correction: FloatParam,
        #[param(name = "Bypass", default = false, flags = "bypass")]
        bypass: BoolParam,
        #[meter]
        meter_l: MeterSlot,
        #[meter]
        meter_r: MeterSlot,
        #[skip]
        shared: Arc<SoralusSharedState>,
    }

    impl SoralusParamsBridge for TestUiParams {
        fn shared_state(&self) -> &Arc<SoralusSharedState> {
            &self.shared
        }
        fn output_gain_param_id() -> u32 {
            u32::from(TestUiParamsParamId::OutputGain)
        }
        fn pitch_correction_param_id() -> u32 {
            u32::from(TestUiParamsParamId::PitchCorrection)
        }
        fn bypass_param_id() -> u32 {
            u32::from(TestUiParamsParamId::Bypass)
        }
        fn meter_left_id() -> u32 {
            u32::from(TestUiParamsParamId::MeterL)
        }
        fn meter_right_id() -> u32 {
            u32::from(TestUiParamsParamId::MeterR)
        }
    }

    struct DummyBridge;
    impl EditorBridge for DummyBridge {
        fn begin_edit(&self, _id: u32) {}
        fn set_param(&self, _id: u32, _normalized: f64) {}
        fn end_edit(&self, _id: u32) {}
        fn request_resize(&self, _w: u32, _h: u32) -> bool {
            true
        }
        fn get_param(&self, _id: u32) -> f64 {
            0.0
        }
        fn get_param_plain(&self, _id: u32) -> f64 {
            0.0
        }
        fn format_param(&self, _id: u32) -> String {
            "0".to_string()
        }
        fn get_meter(&self, _id: u32) -> f32 {
            0.2
        }
        fn get_state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn set_state(&self, _data: Vec<u8>) {}
        fn transport(&self) -> Option<truce_core::TransportInfo> {
            Some(truce_core::TransportInfo::default())
        }
    }

    fn make_styled_context() -> egui::Context {
        let ctx = egui::Context::default();
        ctx.set_visuals(truce_egui::theme::dark());
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "truce_default".to_owned(),
            Arc::new(egui::FontData::from_static(truce_font::JETBRAINS_MONO)),
        );
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .get_mut(&family)
                .unwrap()
                .insert(0, "truce_default".to_owned());
        }
        ctx.set_fonts(fonts);
        ctx
    }

    fn run_headless_frame(
        editor: &mut SoralusEditorUi,
        params: &Arc<TestUiParams>,
        size: (u32, u32),
    ) {
        let ctx = make_styled_context();
        let plugin_ctx = PluginContext::new(Arc::new(DummyBridge), Arc::clone(params));
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(size.0 as f32, size.1 as f32),
            )),
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            editor.ui(ui, &plugin_ctx);
        });
        output.textures_delta.clear();
        assert!(
            !output.shapes.is_empty(),
            "expected egui to produce painted shapes"
        );
    }

    fn assert_no_overlap_or_clipping(editor: &SoralusEditorUi, label: &str) {
        let tb = editor
            .last_toolbar_metrics
            .expect("toolbar metrics recorded");
        assert!(
            tb.row1_content_right <= tb.left_col_right + 0.5,
            "[{label}] toolbar row 1 overflows left column: content_right={} > left_col_right={}",
            tb.row1_content_right,
            tb.left_col_right
        );
        assert!(
            tb.row2_content_right <= tb.left_col_right + 0.5,
            "[{label}] toolbar row 2 overflows left column: content_right={} > left_col_right={}",
            tb.row2_content_right,
            tb.left_col_right
        );
        assert!(
            tb.master_col_left >= tb.left_col_right,
            "[{label}] master strip overlaps left column: master_left={} < left_col_right={}",
            tb.master_col_left,
            tb.left_col_right
        );
        assert!(
            tb.master_col_right <= tb.panel_inner_right + 0.5,
            "[{label}] master strip clips right edge: master_right={} > inner_right={}",
            tb.master_col_right,
            tb.panel_inner_right
        );
        assert!(
            tb.master_content_bottom <= tb.panel_inner_bottom + 0.5,
            "[{label}] master strip knobs clip bottom: bottom={} > inner_bottom={}",
            tb.master_content_bottom,
            tb.panel_inner_bottom
        );

        let insp = editor
            .last_inspector_metrics
            .expect("inspector metrics recorded");
        assert!(
            insp.left_content_right <= insp.left_col_right + 0.5,
            "[{label}] inspector left controls overflow: content_right={} > left_col_right={}",
            insp.left_content_right,
            insp.left_col_right
        );
        assert!(
            insp.right_col_left >= insp.left_col_right,
            "[{label}] inspector right diagnostics overlap left controls: right_left={} < left_right={}",
            insp.right_col_left,
            insp.left_col_right
        );
        assert!(
            insp.right_col_right <= insp.panel_inner_right + 0.5,
            "[{label}] inspector right diagnostics clip edge: right={} > inner_right={}",
            insp.right_col_right,
            insp.panel_inner_right
        );
    }

    #[test]
    fn renders_empty_standalone_demo_selected_and_ara_modes_headlessly() {
        let params = Arc::new(TestUiParams::new());
        let mut editor = SoralusEditorUi::new();

        // 1. Empty standalone/insert frame at default size
        run_headless_frame(&mut editor, &params, DEFAULT_EDITOR_SIZE);
        assert_no_overlap_or_clipping(&editor, "default-empty-standalone");

        // 2. Populated demo melody + selected blob inspector
        params.shared.load_demo_melody();
        let mod_id = params
            .shared
            .read_document(|d| *d.modifications.keys().next().unwrap());
        editor.selected = Some((mod_id, 1));
        run_headless_frame(&mut editor, &params, DEFAULT_EDITOR_SIZE);
        assert_no_overlap_or_clipping(&editor, "default-selected-standalone");

        // 3. ARA 2 connected mode with all roles active
        params.shared.set_ara_status(AraStatusSnapshot {
            connected: true,
            document_name: "Logic Pro Vocal".to_string(),
            roles: AraRoleSummary {
                playback_renderer: true,
                editor_renderer: true,
                editor_view: true,
            },
            source_count: 1,
            region_count: 1,
            analysis_progress: 1.0,
        });
        run_headless_frame(&mut editor, &params, DEFAULT_EDITOR_SIZE);
        assert_no_overlap_or_clipping(&editor, "default-selected-ara");
    }

    #[test]
    fn minimum_editor_size_has_zero_overlap_or_clipping() {
        let params = Arc::new(TestUiParams::new());
        let mut editor = SoralusEditorUi::new();

        // 1. Empty standalone at MIN_EDITOR_SIZE
        run_headless_frame(&mut editor, &params, MIN_EDITOR_SIZE);
        assert_no_overlap_or_clipping(&editor, "min-empty-standalone");

        // 2. Populated demo melody + selected note inspector at MIN_EDITOR_SIZE
        params.shared.load_demo_melody();
        let mod_id = params
            .shared
            .read_document(|d| *d.modifications.keys().next().unwrap());
        editor.selected = Some((mod_id, 1));
        run_headless_frame(&mut editor, &params, MIN_EDITOR_SIZE);
        assert_no_overlap_or_clipping(&editor, "min-selected-standalone");

        // 3. ARA 2 connected with long project name + selected note at MIN_EDITOR_SIZE
        params.shared.set_ara_status(AraStatusSnapshot {
            connected: true,
            document_name: "Very Long Logic Pro Vocal Session Master Mix".to_string(),
            roles: AraRoleSummary {
                playback_renderer: true,
                editor_renderer: true,
                editor_view: true,
            },
            source_count: 4,
            region_count: 12,
            analysis_progress: 1.0,
        });
        run_headless_frame(&mut editor, &params, MIN_EDITOR_SIZE);
        assert_no_overlap_or_clipping(&editor, "min-selected-ara-long-name");
    }
}

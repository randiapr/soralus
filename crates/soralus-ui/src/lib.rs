#![forbid(unsafe_code)]

//! Interactive `egui 0.37` vocal piano-roll editor for Soralus.
//!
//! Renders identically inside `truce-standalone` and all major DAW plugin windows
//! (Logic Pro AU v2 + ARA 2, Pro Tools AAX + ARA 2, Cubase VST3 + ARA 2 Lower Zone,
//! FL Studio VST3 Insert + Transfer Capture, and CLAP) via `truce-egui`.

mod about;
mod inspector;
mod piano_roll;
mod preferences;
mod ruler;

use egui::{Color32, RichText, Stroke, Vec2};
use soralus_core::{
    AlgorithmMode, AudioCommand, AudioModificationId, EditTool, LoadingProgress, NoteBlobId,
    SoralusSharedState, VocalInputType,
};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use truce_core::editor::{PluginContext, PluginContextReadF32};
use truce_egui::EditorUi;
use truce_egui::widgets::{level_meter, param_knob};
use truce_params::Params;

/// Default initial editor window size `(width, height)` in logical points.
pub const DEFAULT_EDITOR_SIZE: (u32, u32) = (1180, 700);
/// Minimum editor window size `(width, height)` in logical points guaranteed
/// to display all session controls, core pitch-correction knobs, and inspector
/// without overlap or clipping across compact DAW wrappers (FL Studio, Pro Tools)
/// and docked Lower Zones (Cubase, Logic Pro).
pub const MIN_EDITOR_SIZE: (u32, u32) = (780, 380);
/// Maximum editor window size `(width, height)` in logical points.
pub const MAX_EDITOR_SIZE: (u32, u32) = (2560, 1600);

/// Band 1: compact single-row DAW session, Transfer, Input Type & Vocal Mode bar.
const HEADER_HEIGHT: f32 = 36.0;
/// Band 2: Edit tools + full-height Core Pitch-Correction Knob Deck (6 knobs + stereo meter).
const KNOB_DECK_HEIGHT: f32 = 96.0;
const TOOLBAR_PAD_X: i8 = 10;
const TOOLBAR_PAD_Y: i8 = 5;
/// Width reserved for the right-hand Core Pitch-Correction Knob Deck
/// (`Retune`, `Human`, `Flex`, `Center`, `Formant`, `Out` knobs + stereo meter).
const MASTER_STRIP_WIDTH: f32 = 428.0;
const MASTER_STRIP_GAP: f32 = 10.0;

/// Bridge trait implemented by `SoralusParams` so `soralus-ui` stays decoupled
/// from the plugin crate's concrete parameter struct.
pub trait SoralusParamsBridge: Params {
    fn shared_state(&self) -> &Arc<SoralusSharedState>;
    fn output_gain_param_id() -> u32;
    fn pitch_correction_param_id() -> u32;
    fn retune_speed_param_id() -> u32;
    fn humanize_param_id() -> u32;
    fn flex_tune_param_id() -> u32;
    fn formant_shift_param_id() -> u32;
    fn bypass_param_id() -> u32;
    fn meter_left_id() -> u32;
    fn meter_right_id() -> u32;
}

/// Studio color palette shared across canvas, ruler, and inspector.
pub(crate) struct Palette;

impl Palette {
    pub const BG_DARK: Color32 = Color32::from_rgb(238, 241, 246);
    pub const BG_PANEL: Color32 = Color32::from_rgb(24, 27, 35);
    pub const BG_DECK: Color32 = Color32::from_rgb(20, 23, 30);
    pub const BG_LANE_WHITE: Color32 = Color32::from_rgb(245, 247, 250);
    pub const BG_LANE_BLACK: Color32 = Color32::from_rgb(227, 232, 240);
    pub const GRID_BAR: Color32 = Color32::from_rgb(148, 158, 176);
    pub const GRID_BEAT: Color32 = Color32::from_rgb(204, 211, 222);
    pub const ACCENT_ORANGE: Color32 = Color32::from_rgb(235, 134, 42);
    pub const ACCENT_CYAN: Color32 = Color32::from_rgb(34, 178, 194);
    pub const ACCENT_GREEN: Color32 = Color32::from_rgb(52, 184, 110);
    pub const ACCENT_PURPLE: Color32 = Color32::from_rgb(142, 98, 224);
    pub const PLAYHEAD: Color32 = Color32::from_rgb(228, 46, 56);
    pub const WAVEFORM: Color32 = Color32::from_rgba_premultiplied(45, 52, 64, 95);
    pub const SIBILANCE: Color32 = Color32::from_rgba_premultiplied(8, 14, 23, 28);
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(152, 160, 178);
    pub const BORDER: Color32 = Color32::from_rgb(48, 53, 66);
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct HeaderLayoutMetrics {
    left_content_right: f32,
    left_col_right: f32,
    right_col_left: f32,
    right_col_right: f32,
    panel_inner_right: f32,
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

#[derive(Default)]
struct TransferCaptureBuffer {
    channels: Vec<Vec<f32>>,
    start_sample: Option<i64>,
    saw_daw_playing: bool,
}

impl TransferCaptureBuffer {
    fn clear(&mut self) {
        self.channels.clear();
        self.start_sample = None;
        self.saw_daw_playing = false;
    }

    fn num_frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }
}

/// Active timeline ruler display mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TimeframeMode {
    /// Show both musical bars/beats and `MM:SS.t` timeframe timestamps.
    #[default]
    BarsAndTime,
    /// Show `MM:SS.t` timeframe timestamps only.
    TimeOnly,
    /// Show musical bars & beats only.
    BarsOnly,
}

impl TimeframeMode {
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::BarsAndTime => Self::TimeOnly,
            Self::TimeOnly => Self::BarsOnly,
            Self::BarsOnly => Self::BarsAndTime,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::BarsAndTime => "Bars+Time",
            Self::TimeOnly => "Time",
            Self::BarsOnly => "Bars",
        }
    }
}

/// Active playhead scrubbing state while dragging the playhead marker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlayheadScrubState {
    #[default]
    Idle,
    Scrubbing {
        resume_on_release: bool,
    },
}

impl PlayheadScrubState {
    pub(crate) const fn is_scrubbing(self) -> bool {
        matches!(self, Self::Scrubbing { .. })
    }
}

/// View & interaction state owned by the editor instance.
pub struct SoralusEditorUi {
    pub(crate) tool: EditTool,
    pub(crate) snap_semitone: bool,
    pub(crate) loop_enabled: bool,
    pub(crate) follow_playhead: bool,
    pub(crate) timeframe_mode: TimeframeMode,
    /// Horizontal pixels per second on the timeline (`MIN_PX_PER_SECOND..=MAX_PX_PER_SECOND`).
    pub(crate) px_per_second: f32,
    /// Horizontal scroll offset in seconds.
    pub(crate) scroll_seconds: f64,
    /// Vertical pixels per semitone on the piano roll (`MIN_PX_PER_SEMITONE..=MAX_PX_PER_SEMITONE`).
    pub(crate) px_per_semitone: f32,
    /// Top-most visible MIDI note (e.g., 81 = A5).
    pub(crate) top_midi: f32,
    /// Most recently rendered piano-roll canvas dimensions (used by keyboard zoom & Fit).
    pub(crate) last_canvas_width: f32,
    pub(crate) last_canvas_height: f32,
    /// Primary selected `(modification_id, blob_id)`.
    pub(crate) selected: Option<(AudioModificationId, NoteBlobId)>,
    /// All currently selected `(modification_id, blob_id)` pairs (supports multi-note editing).
    pub(crate) selected_blobs: BTreeSet<(AudioModificationId, NoteBlobId)>,
    /// Blob targeted by the most recent right-click context menu.
    pub(crate) context_blob: Option<(AudioModificationId, NoteBlobId)>,
    /// Active drag interaction state for smooth delta accumulation.
    pub(crate) drag_origin: Option<DragOrigin>,
    /// Active horizontal drag state for moving one or more note separations.
    pub(crate) sep_drag: Option<SeparationDragState>,
    /// Active marquee box-selection anchor on empty canvas.
    pub(crate) marquee_origin: Option<egui::Pos2>,
    /// Active playhead marker scrub state (pauses audio during drag, resumes on release).
    pub(crate) playhead_scrub: PlayheadScrubState,
    /// MIDI note currently pressed on the left piano keyboard gutter (if any).
    pub(crate) pressed_piano_key: Option<i32>,
    /// Whether the `About Soralus` modal dialog is currently visible.
    pub(crate) about_modal: about::AboutModalState,
    /// Whether the `Preferences → Shortcuts` modal dialog is currently visible.
    pub(crate) preferences_modal: preferences::PreferencesModalState,
    /// Customizable keyboard shortcuts (initialized to studio defaults).
    pub(crate) shortcuts: preferences::ShortcutPreferences,
    /// Timestamp of last Note Separation shortcut press (to detect quick double-tap -> Separation Type).
    last_sep_shortcut_at: Option<Instant>,
    /// Standalone BPM editor value.
    pub(crate) standalone_bpm: f64,
    /// Last async file-open error or status message.
    pub(crate) status_banner: Arc<Mutex<Option<String>>>,
    /// UI-side accumulator for lock-free Insert Transfer Capture (FL Studio & non-ARA DAWs).
    transfer_buf: TransferCaptureBuffer,
    #[cfg(test)]
    last_header_metrics: Option<HeaderLayoutMetrics>,
    #[cfg(test)]
    last_toolbar_metrics: Option<ToolbarLayoutMetrics>,
    #[cfg(test)]
    last_inspector_metrics: Option<inspector::InspectorLayoutMetrics>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DragOrigin {
    pub mod_id: AudioModificationId,
    pub blob_id: NoteBlobId,
    pub detected_midi: f32,
    pub start_pitch_offset: f32,
    pub start_fine_cents: f32,
    pub start_formant_shift: f32,
    pub start_time_offset: i64,
    pub start_end_offset: i64,
    pub start_gain_db: f32,
    pub start_muted: bool,
    pub resize_right_edge: bool,
    pub start_pointer: egui::Pos2,
}

/// Active horizontal drag state for moving one or more note separations simultaneously.
#[derive(Clone, Debug)]
pub(crate) struct SeparationDragState {
    pub mod_id: AudioModificationId,
    pub sample_rate: f64,
    pub start_pointer_x: f32,
    /// `(left_blob_id, right_blob_id, initial_boundary_sample)` for every separation being moved.
    pub targets: Vec<(NoteBlobId, NoteBlobId, usize)>,
}

impl Default for SoralusEditorUi {
    fn default() -> Self {
        Self::new()
    }
}

impl SoralusEditorUi {
    pub(crate) const MIN_PX_PER_SECOND: f32 = 30.0;
    pub(crate) const MAX_PX_PER_SECOND: f32 = 1400.0;
    pub(crate) const MIN_PX_PER_SEMITONE: f32 = 10.0;
    pub(crate) const MAX_PX_PER_SEMITONE: f32 = 56.0;

    #[must_use]
    pub fn new() -> Self {
        Self {
            tool: EditTool::Pitch,
            snap_semitone: true,
            loop_enabled: true,
            follow_playhead: true,
            timeframe_mode: TimeframeMode::BarsAndTime,
            px_per_second: 180.0,
            scroll_seconds: 0.0,
            px_per_semitone: 22.0,
            top_midi: 81.0,
            last_canvas_width: 800.0,
            last_canvas_height: 360.0,
            selected: None,
            selected_blobs: BTreeSet::new(),
            context_blob: None,
            drag_origin: None,
            sep_drag: None,
            marquee_origin: None,
            playhead_scrub: PlayheadScrubState::Idle,
            pressed_piano_key: None,
            about_modal: about::AboutModalState::Closed,
            preferences_modal: preferences::PreferencesModalState::Closed,
            shortcuts: preferences::ShortcutPreferences::default(),
            last_sep_shortcut_at: None,
            standalone_bpm: 120.0,
            status_banner: Arc::new(Mutex::new(None)),
            transfer_buf: TransferCaptureBuffer::default(),
            #[cfg(test)]
            last_header_metrics: None,
            #[cfg(test)]
            last_toolbar_metrics: None,
            #[cfg(test)]
            last_inspector_metrics: None,
        }
    }

    /// Zoom horizontally by `factor` while keeping the timestamp at `anchor_x_in_canvas` fixed.
    pub(crate) fn zoom_horizontal_at(&mut self, factor: f32, anchor_x_in_canvas: f32) {
        let anchor_x = anchor_x_in_canvas.max(0.0);
        let anchor_time =
            self.scroll_seconds + f64::from(anchor_x) / f64::from(self.px_per_second.max(1.0));
        let next_pps =
            (self.px_per_second * factor).clamp(Self::MIN_PX_PER_SECOND, Self::MAX_PX_PER_SECOND);
        self.px_per_second = next_pps;
        self.scroll_seconds = (anchor_time - f64::from(anchor_x) / f64::from(next_pps)).max(0.0);
    }

    /// Zoom vertically (pitch lanes) by `factor` while keeping the MIDI pitch at `anchor_y_in_canvas` fixed.
    pub(crate) fn zoom_vertical_at(&mut self, factor: f32, anchor_y_in_canvas: f32) {
        let anchor_y = anchor_y_in_canvas.max(0.0);
        let anchor_midi = self.top_midi - anchor_y / self.px_per_semitone.max(1.0);
        let next_ppst = (self.px_per_semitone * factor)
            .clamp(Self::MIN_PX_PER_SEMITONE, Self::MAX_PX_PER_SEMITONE);
        self.px_per_semitone = next_ppst;
        self.top_midi = (anchor_midi + anchor_y / next_ppst).clamp(48.0, 108.0);
    }

    pub(crate) fn set_banner(&self, msg: String) {
        if let Ok(mut b) = self.status_banner.lock() {
            *b = Some(msg);
        }
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selected = None;
        self.selected_blobs.clear();
    }

    pub(crate) fn select_single(&mut self, item: (AudioModificationId, NoteBlobId)) {
        self.selected_blobs.clear();
        self.selected_blobs.insert(item);
        self.selected = Some(item);
    }

    pub(crate) fn toggle_select(&mut self, item: (AudioModificationId, NoteBlobId)) {
        if self.selected_blobs.contains(&item) {
            self.selected_blobs.remove(&item);
            if self.selected == Some(item) {
                self.selected = self.selected_blobs.iter().next().copied();
            }
        } else {
            self.selected_blobs.insert(item);
            self.selected = Some(item);
        }
    }

    pub(crate) fn select_many(
        &mut self,
        items: impl IntoIterator<Item = (AudioModificationId, NoteBlobId)>,
    ) {
        self.selected_blobs.clear();
        self.selected = None;
        for item in items {
            if self.selected.is_none() {
                self.selected = Some(item);
            }
            self.selected_blobs.insert(item);
        }
    }

    #[must_use]
    pub(crate) fn is_selected(&self, mod_id: AudioModificationId, blob_id: NoteBlobId) -> bool {
        self.selected_blobs.contains(&(mod_id, blob_id)) || self.selected == Some((mod_id, blob_id))
    }

    #[must_use]
    pub(crate) fn selected_ids_for_mod(&self, mod_id: AudioModificationId) -> Vec<NoteBlobId> {
        let mut ids: Vec<NoteBlobId> = self
            .selected_blobs
            .iter()
            .filter_map(|&(m, b)| (m == mod_id).then_some(b))
            .collect();
        if ids.is_empty()
            && let Some((m, b)) = self.selected
            && m == mod_id
        {
            ids.push(b);
        }
        ids
    }

    #[must_use]
    pub(crate) fn selection_count(&self) -> usize {
        if self.selected_blobs.is_empty() {
            usize::from(self.selected.is_some())
        } else {
            self.selected_blobs.len()
        }
    }

    /// Handle pressing the Note Separation Tool shortcut (`F6` by default):
    /// first press selects `NoteSeparation`; pressing twice within 450 ms selects `SeparationType`.
    pub(crate) fn trigger_note_separation_shortcut(&mut self, now: Instant) {
        const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(450);
        if self.tool == EditTool::NoteSeparation
            && self
                .last_sep_shortcut_at
                .is_some_and(|prev| now.duration_since(prev) <= DOUBLE_TAP_WINDOW)
        {
            self.tool = EditTool::SeparationType;
            self.last_sep_shortcut_at = None;
        } else {
            self.tool = EditTool::NoteSeparation;
            self.last_sep_shortcut_at = Some(now);
        }
    }

    /// Execute the "Separate Note" command on selected notes (or `target_override`).
    pub(crate) fn execute_separate_note(
        &mut self,
        shared: &SoralusSharedState,
        target_override: Option<(AudioModificationId, NoteBlobId)>,
    ) {
        let target_mod = target_override
            .map(|(m, _)| m)
            .or_else(|| self.selected.map(|(m, _)| m));
        let Some(mod_id) = target_mod else {
            return;
        };
        let mut ids = self.selected_ids_for_mod(mod_id);
        if ids.is_empty()
            && let Some((m, b)) = target_override
            && m == mod_id
        {
            ids.push(b);
        }
        if ids.is_empty() {
            return;
        }
        let pairs = shared.auto_separate_notes(mod_id, &ids);
        if pairs.is_empty() {
            self.set_banner("Note too short to separate".to_owned());
        } else {
            let mut next_sel = Vec::with_capacity(pairs.len() * 2);
            for (l, r) in &pairs {
                next_sel.push((mod_id, *l));
                next_sel.push((mod_id, *r));
            }
            self.select_many(next_sel);
            self.set_banner(format!("Separated {} note(s)", pairs.len()));
        }
    }

    /// Execute the "Separate Notes as Trills" command (Melodic mode only).
    pub(crate) fn execute_separate_notes_as_trills(
        &mut self,
        shared: &SoralusSharedState,
        target_override: Option<(AudioModificationId, NoteBlobId)>,
    ) {
        let target_mod = target_override
            .map(|(m, _)| m)
            .or_else(|| self.selected.map(|(m, _)| m));
        let Some(mod_id) = target_mod else {
            return;
        };
        let mut ids = self.selected_ids_for_mod(mod_id);
        if ids.is_empty()
            && let Some((m, b)) = target_override
            && m == mod_id
        {
            ids.push(b);
        }
        if ids.is_empty() {
            return;
        }
        match shared.separate_notes_as_trills(mod_id, &ids) {
            Ok(created) if !created.is_empty() => {
                self.select_many(created.iter().map(|&b| (mod_id, b)));
                self.set_banner(format!("Separated into {} trill segments", created.len()));
            }
            Ok(_) => {
                self.set_banner(
                    "Pitch curve fluctuations too subtle for trill separation".to_owned(),
                );
            }
            Err(msg) => {
                self.set_banner(msg.to_owned());
            }
        }
    }

    /// Execute the "Merge Notes" command on a single selected note (merging with its follower).
    pub(crate) fn execute_merge_notes(
        &mut self,
        shared: &SoralusSharedState,
        target_override: Option<(AudioModificationId, NoteBlobId)>,
    ) {
        if self.selection_count() > 1 {
            return;
        }
        let Some((mod_id, blob_id)) = self.selected.or(target_override) else {
            return;
        };
        if let Some(merged_id) = shared.merge_note_with_next(mod_id, blob_id) {
            self.select_single((mod_id, merged_id));
            self.set_banner("Merged note with following note".to_owned());
        }
    }

    pub(crate) fn spawn_algorithm_change(
        &mut self,
        shared: Arc<SoralusSharedState>,
        algorithm: AlgorithmMode,
    ) {
        if shared.is_loading() {
            return;
        }
        self.clear_selection();
        let banner = Arc::clone(&self.status_banner);
        std::thread::spawn(move || {
            shared.set_algorithm_mode(algorithm);
            if let Ok(mut b) = banner.lock() {
                *b = Some(format!("Re-analyzed in {} mode", algorithm.short_label()));
            }
        });
    }

    fn spawn_input_type_change(
        &mut self,
        shared: Arc<SoralusSharedState>,
        input_type: VocalInputType,
    ) {
        if shared.is_loading() {
            return;
        }
        self.clear_selection();
        let banner = Arc::clone(&self.status_banner);
        std::thread::spawn(move || {
            shared.set_input_type(input_type);
            let (lo, hi) = input_type.frequency_range_hz();
            if let Ok(mut b) = banner.lock() {
                *b = Some(format!(
                    "Input Type: {} ({lo:.0}–{hi:.0} Hz)",
                    input_type.label()
                ));
            }
        });
    }

    fn spawn_file_open_dialog(&self, shared: Arc<SoralusSharedState>) {
        if shared.is_loading() {
            return;
        }
        let banner = Arc::clone(&self.status_banner);
        let algorithm = shared.current_algorithm_mode();
        let input_type = shared.current_input_type();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Open Vocal Audio File in Soralus")
                .add_filter("Audio Files", &["wav", "flac", "mp3", "ogg", "aiff", "aif"])
                .pick_file();
            if let Some(path) = picked {
                match shared.load_standalone_file_with_vocal(&path, algorithm, input_type) {
                    Ok(_) => {
                        if let Ok(mut b) = banner.lock() {
                            *b = Some(format!(
                                "Loaded {} ({}, {})",
                                path.file_name().and_then(|n| n.to_str()).unwrap_or("vocal"),
                                algorithm.short_label(),
                                input_type.label()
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

    /// Drain lock-free RT Transfer Capture chunks from the audio thread and auto-finalize
    /// when the DAW transport stops after recording (Melodyne Transfer workflow for FL Studio
    /// and non-ARA insert slots).
    fn poll_transfer_capture(&mut self, ui: &egui::Ui, shared: &SoralusSharedState) {
        if !shared.is_transfer_armed() {
            return;
        }
        while let Some(chunk) = shared.pop_transfer_chunk() {
            let frames = usize::from(chunk.frames);
            if frames == 0 {
                continue;
            }
            if self.transfer_buf.start_sample.is_none() {
                self.transfer_buf.start_sample = Some(chunk.daw_sample_pos);
            }
            let ch_count = usize::from(chunk.num_channels.clamp(1, 2));
            if self.transfer_buf.channels.len() != ch_count {
                self.transfer_buf.channels = vec![Vec::new(); ch_count];
            }
            self.transfer_buf.channels[0].extend_from_slice(&chunk.left[..frames]);
            if ch_count >= 2 {
                self.transfer_buf.channels[1].extend_from_slice(&chunk.right[..frames]);
            }
        }

        if shared.is_daw_playing() {
            self.transfer_buf.saw_daw_playing = true;
        } else if self.transfer_buf.saw_daw_playing && self.transfer_buf.num_frames() >= 2048 {
            self.finalize_transfer_capture(shared);
            return;
        }

        ui.ctx().request_repaint();
    }

    fn finalize_transfer_capture(&mut self, shared: &SoralusSharedState) {
        let frames = self.transfer_buf.num_frames();
        if frames >= 512 {
            let channels = std::mem::take(&mut self.transfer_buf.channels);
            let start = self.transfer_buf.start_sample.unwrap_or(0);
            let sr = shared.sample_rate().max(1.0);
            if shared.finalize_transfer(channels, start, sr).is_some() {
                self.clear_selection();
                self.set_banner(format!(
                    "Transfer captured {:.2}s ({}, {})",
                    frames as f64 / sr,
                    shared.current_algorithm_mode().short_label(),
                    shared.current_input_type().label()
                ));
            }
        } else {
            shared.set_transfer_armed(false);
        }
        self.transfer_buf.clear();
    }

    pub(crate) fn fit_timeline_to_view(&mut self, shared: &SoralusSharedState, viewport_w: f32) {
        let (dur, pitch_bounds) = shared.read_document(|doc| {
            let dur = doc.total_duration_seconds();
            let mut min_m = f32::INFINITY;
            let mut max_m = f32::NEG_INFINITY;
            for src in doc.sources.values() {
                for b in &src.detected_blobs {
                    let m = b.effective_midi();
                    min_m = min_m.min(m);
                    max_m = max_m.max(m);
                }
            }
            let bounds = if min_m.is_finite() && max_m.is_finite() {
                Some((min_m, max_m))
            } else {
                None
            };
            (dur, bounds)
        });

        if dur > 0.05 && viewport_w > 60.0 {
            self.scroll_seconds = 0.0;
            self.px_per_second = ((viewport_w - 24.0) / dur as f32)
                .clamp(Self::MIN_PX_PER_SECOND, Self::MAX_PX_PER_SECOND);
        }
        if let Some((min_m, max_m)) = pitch_bounds {
            let span_st = (max_m - min_m + 6.0).max(12.0);
            let h = self.last_canvas_height.max(120.0);
            self.px_per_semitone =
                (h / span_st).clamp(Self::MIN_PX_PER_SEMITONE, Self::MAX_PX_PER_SEMITONE);
            let visible_st = h / self.px_per_semitone;
            let center_m = f32::midpoint(min_m, max_m);
            self.top_midi = (center_m + visible_st * 0.5).clamp(48.0, 108.0);
        }
    }

    /// Claim plain keyboard shortcuts with `truce-egui` so they reach `egui` instead of
    /// bubbling to the host; unclaimed keys (like `Space`) stay routed to `truce-standalone` / DAW.
    fn claim_editor_keys(
        &self,
        ctx: &egui::Context,
        shared: &SoralusSharedState,
        ara_connected: bool,
    ) {
        if self.about_modal.is_open() || self.preferences_modal.is_open() {
            truce_egui::claim_keys(ctx, &[egui::Key::Escape]);
            return;
        }
        let mut keys = self.shortcuts.claimed_keys();
        keys.extend_from_slice(&[
            egui::Key::Equals,
            egui::Key::Plus,
            egui::Key::Minus,
            egui::Key::F,
            egui::Key::Num0,
            egui::Key::A,
        ]);
        truce_egui::claim_keys(ctx, &keys);
        if self.selection_count() > 0 {
            truce_egui::claim_keys(
                ctx,
                &[
                    egui::Key::M,
                    egui::Key::S,
                    egui::Key::Delete,
                    egui::Key::Backspace,
                ],
            );
        }
        if !ara_connected && !shared.is_daw_playing() {
            truce_egui::claim_keys(ctx, &[egui::Key::Enter]);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn handle_daw_shortcuts(
        &mut self,
        ui: &egui::Ui,
        shared: &SoralusSharedState,
        ara_connected: bool,
        pitch_center: f32,
        global_formant: f32,
    ) {
        self.claim_editor_keys(ui.ctx(), shared, ara_connected);

        if self.about_modal.is_open() {
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.about_modal.close();
            }
            return;
        }
        if self.preferences_modal.is_open() {
            if !self.preferences_modal.is_capturing()
                && ui.input(|i| i.key_pressed(egui::Key::Escape))
            {
                self.preferences_modal.close();
            }
            return;
        }

        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let mut needs_repaint = false;
        let mut run_separate_note = false;
        let mut run_separate_trills = false;
        let mut run_merge_notes = false;
        let mut select_all = false;
        let mut sep_shortcut_pressed = false;
        let shortcuts = self.shortcuts.clone();

        ui.input(|i| {
            if shortcuts.tool_pitch.pressed(i) {
                self.tool = EditTool::Pitch;
            } else if shortcuts.tool_timing.pressed(i) {
                self.tool = EditTool::Timing;
            } else if shortcuts.tool_gain.pressed(i) {
                self.tool = EditTool::Gain;
            } else if shortcuts.tool_formant.pressed(i) {
                self.tool = EditTool::Formant;
            } else if shortcuts.tool_separation_type.is_some_and(|b| b.pressed(i)) {
                self.tool = EditTool::SeparationType;
            } else if shortcuts.tool_note_separation.pressed(i)
                || (i.key_pressed(egui::Key::Num5)
                    && !i.modifiers.command
                    && !i.modifiers.ctrl
                    && !i.modifiers.alt
                    && !i.modifiers.shift)
            {
                sep_shortcut_pressed = true;
            } else if i.key_pressed(egui::Key::F6) && i.modifiers.shift {
                self.tool = EditTool::SeparationType;
            }

            if shortcuts.separate_note.is_some_and(|b| b.pressed(i)) {
                run_separate_note = true;
            }
            if shortcuts
                .separate_notes_as_trills
                .is_some_and(|b| b.pressed(i))
            {
                run_separate_trills = true;
            }
            if shortcuts.merge_notes.is_some_and(|b| b.pressed(i)) {
                run_merge_notes = true;
            }

            if i.key_pressed(egui::Key::A) && (i.modifiers.command || i.modifiers.ctrl) {
                select_all = true;
            }

            let targets: Vec<(AudioModificationId, NoteBlobId)> = if self.selected_blobs.is_empty()
            {
                self.selected.into_iter().collect()
            } else {
                self.selected_blobs.iter().copied().collect()
            };

            if !targets.is_empty() {
                if i.key_pressed(egui::Key::M) && !i.modifiers.any() {
                    for &(mod_id, blob_id) in &targets {
                        if let Some(mut blob) = shared.read_document(|doc| {
                            doc.effective_blobs_for_modification(mod_id)
                                .into_iter()
                                .find(|b| b.id == blob_id)
                        }) {
                            blob.muted = !blob.muted;
                            shared.upsert_blob_edit(mod_id, blob.to_edit());
                        }
                    }
                } else if i.key_pressed(egui::Key::S) && !i.modifiers.any() {
                    for &(mod_id, blob_id) in &targets {
                        if let Some(mut blob) = shared.read_document(|doc| {
                            doc.effective_blobs_for_modification(mod_id)
                                .into_iter()
                                .find(|b| b.id == blob_id)
                        }) {
                            blob.snap_to_nearest_semitone();
                            shared.upsert_blob_edit(mod_id, blob.to_edit());
                        }
                    }
                    if let Some(&(mod_id, blob_id)) = targets.first() {
                        shared.audition_blob(mod_id, blob_id, pitch_center, global_formant);
                    }
                } else if (i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
                    && !i.modifiers.any()
                {
                    for &(mod_id, blob_id) in &targets {
                        if let Some(mut blob) = shared.read_document(|doc| {
                            doc.effective_blobs_for_modification(mod_id)
                                .into_iter()
                                .find(|b| b.id == blob_id)
                        }) {
                            blob.reset_edits();
                            shared.upsert_blob_edit(mod_id, blob.to_edit());
                        }
                    }
                }
            }

            if !ara_connected && !shared.is_daw_playing() {
                if i.key_pressed(egui::Key::Space) {
                    if shared.is_standalone_playing() {
                        shared.send_audio_command(AudioCommand::StandaloneStop);
                    } else {
                        shared.send_audio_command(AudioCommand::StandalonePlay);
                    }
                }
                if i.key_pressed(egui::Key::Enter) {
                    shared.seek_playhead(0);
                    self.scroll_seconds = 0.0;
                    needs_repaint = true;
                }
            }

            // Piano-roll zoom shortcuts: +/= zoom in, - zoom out (hold Shift for vertical pitch zoom), F or 0 = Fit.
            let center_x = self.last_canvas_width * 0.5;
            let center_y = self.last_canvas_height * 0.5;
            if i.key_pressed(egui::Key::Equals) || i.key_pressed(egui::Key::Plus) {
                if i.modifiers.shift {
                    self.zoom_vertical_at(1.22, center_y);
                } else {
                    self.zoom_horizontal_at(1.28, center_x);
                }
            } else if i.key_pressed(egui::Key::Minus) {
                if i.modifiers.shift {
                    self.zoom_vertical_at(0.82, center_y);
                } else {
                    self.zoom_horizontal_at(0.78, center_x);
                }
            } else if (i.key_pressed(egui::Key::F) || i.key_pressed(egui::Key::Num0))
                && !i.modifiers.command
                && !i.modifiers.ctrl
            {
                let w = self.last_canvas_width;
                self.fit_timeline_to_view(shared, w);
            }
        });

        if sep_shortcut_pressed {
            self.trigger_note_separation_shortcut(Instant::now());
            needs_repaint = true;
        }
        if select_all {
            let all_items = shared.read_document(|doc| {
                let mut out = Vec::new();
                for (&mod_id, m) in &doc.modifications {
                    if let Some(src) = doc.sources.get(&m.source_id) {
                        for b in &src.detected_blobs {
                            out.push((mod_id, b.id));
                        }
                    }
                }
                out
            });
            self.select_many(all_items);
            needs_repaint = true;
        }
        if run_separate_note {
            self.execute_separate_note(shared, None);
            needs_repaint = true;
        }
        if run_separate_trills {
            self.execute_separate_notes_as_trills(shared, None);
            needs_repaint = true;
        }
        if run_merge_notes {
            self.execute_merge_notes(shared, None);
            needs_repaint = true;
        }
        if needs_repaint {
            ui.ctx().request_repaint();
        }
    }
}

/// Draw a crisp `HiDPI` 20×20 Soralus brand mark (obsidian tile + S pitch curve + amber/cyan blobs).
pub(crate) fn draw_brand_icon(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect(
        rect,
        egui::CornerRadius::same((size * 0.24).round() as u8),
        Color32::from_rgb(20, 24, 34),
        Stroke::new(1.0, Color32::from_rgb(56, 64, 82)),
        egui::StrokeKind::Inside,
    );
    let x = |u: f32| rect.min.x + u * size;
    let y = |v: f32| rect.min.y + v * size;
    let pts = vec![
        egui::pos2(x(0.72), y(0.24)),
        egui::pos2(x(0.36), y(0.26)),
        egui::pos2(x(0.26), y(0.38)),
        egui::pos2(x(0.50), y(0.50)),
        egui::pos2(x(0.74), y(0.62)),
        egui::pos2(x(0.64), y(0.74)),
        egui::pos2(x(0.28), y(0.76)),
    ];
    p.add(egui::Shape::line(
        pts,
        Stroke::new(size * 0.11, Palette::ACCENT_CYAN),
    ));
    // Top amber, middle cyan, bottom amber vocal note-blob capsules
    let blob_h = size * 0.16;
    let blob_w = size * 0.30;
    let r = egui::CornerRadius::same((blob_h * 0.5).round() as u8);
    p.rect_filled(
        egui::Rect::from_center_size(egui::pos2(x(0.68), y(0.24)), Vec2::new(blob_w, blob_h)),
        r,
        Palette::ACCENT_ORANGE,
    );
    p.rect_filled(
        egui::Rect::from_center_size(egui::pos2(x(0.50), y(0.50)), Vec2::new(blob_w, blob_h)),
        r,
        Palette::ACCENT_CYAN,
    );
    p.rect_filled(
        egui::Rect::from_center_size(egui::pos2(x(0.32), y(0.76)), Vec2::new(blob_w, blob_h)),
        r,
        Palette::ACCENT_ORANGE,
    );
}

/// Paint a centered floating studio progress bar card over `area` while decoding/analyzing audio.
fn draw_loading_overlay(ui: &egui::Ui, area: egui::Rect, progress: &LoadingProgress) {
    let painter = ui.painter_at(area);
    painter.rect_filled(area, 0.0, Color32::from_rgba_unmultiplied(18, 22, 30, 120));

    let card_w = 340.0_f32.min((area.width() - 32.0).max(200.0));
    let card_h = 84.0;
    let card_rect = egui::Rect::from_center_size(area.center(), Vec2::new(card_w, card_h));

    painter.rect(
        card_rect,
        egui::CornerRadius::same(8),
        Color32::from_rgb(24, 28, 38),
        Stroke::new(1.2, Color32::from_rgb(66, 76, 98)),
        egui::StrokeKind::Inside,
    );

    let frac = progress.fraction.clamp(0.0, 1.0);
    let pct = (frac * 100.0).round() as u32;
    let pad_x = 16.0;
    let header_y = card_rect.min.y + 22.0;

    painter.text(
        egui::pos2(card_rect.min.x + pad_x, header_y),
        egui::Align2::LEFT_CENTER,
        &progress.label,
        egui::FontId::proportional(12.5),
        Color32::from_rgb(236, 240, 248),
    );
    painter.text(
        egui::pos2(card_rect.max.x - pad_x, header_y),
        egui::Align2::RIGHT_CENTER,
        format!("{pct}%"),
        egui::FontId::monospace(12.0),
        Palette::ACCENT_CYAN,
    );

    let bar_rect = egui::Rect::from_min_max(
        egui::pos2(card_rect.min.x + pad_x, card_rect.min.y + 44.0),
        egui::pos2(card_rect.max.x - pad_x, card_rect.min.y + 60.0),
    );
    painter.rect(
        bar_rect,
        egui::CornerRadius::same(6),
        Color32::from_rgb(38, 44, 58),
        Stroke::new(1.0, Color32::from_rgb(58, 66, 84)),
        egui::StrokeKind::Inside,
    );

    let fill_w = (bar_rect.width() * frac).clamp(0.0, bar_rect.width());
    if fill_w > 1.0 {
        let fill_rect =
            egui::Rect::from_min_size(bar_rect.min, Vec2::new(fill_w, bar_rect.height()));
        painter.rect_filled(fill_rect, egui::CornerRadius::same(6), Palette::ACCENT_CYAN);
    }
}

impl<P: SoralusParamsBridge + 'static> EditorUi<P> for SoralusEditorUi {
    #[allow(clippy::too_many_lines)]
    fn ui(&mut self, ui: &mut egui::Ui, state: &PluginContext<P>) {
        let shared = Arc::clone(state.params().shared_state());
        shared.sync_render_plan_if_stale();
        self.poll_transfer_capture(ui, &shared);

        // Safety guard: release scrub state if pointer left the window mid-drag.
        if let PlayheadScrubState::Scrubbing { resume_on_release } = self.playhead_scrub
            && !ui.input(|i| i.pointer.any_down())
        {
            if resume_on_release {
                shared.send_audio_command(AudioCommand::StandalonePlay);
            }
            self.playhead_scrub = PlayheadScrubState::Idle;
        }

        let ara = shared.ara_status();
        let pitch_center = state
            .get_param(P::pitch_correction_param_id())
            .clamp(0.0, 1.0);
        let global_formant = state
            .get_param(P::formant_shift_param_id())
            .clamp(-12.0, 12.0);

        self.handle_daw_shortcuts(ui, &shared, ara.connected, pitch_center, global_formant);

        let current_algo = shared.current_algorithm_mode();
        let current_input = shared.current_input_type();
        let transfer_armed = shared.is_transfer_armed();
        let loading_progress = shared.loading_progress();
        let is_loading = loading_progress.is_some();
        if is_loading {
            ui.ctx().request_repaint();
        }

        // --- Band 1: Top DAW Session, Transfer, Vocal Mode & Input Type Header Bar ---
        egui::Panel::top("soralus_header")
            .exact_size(HEADER_HEIGHT)
            .frame(
                egui::Frame::NONE
                    .fill(Palette::BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(TOOLBAR_PAD_X, 4))
                    .stroke(Stroke::new(1.0, Palette::BORDER)),
            )
            .show(ui, |ui| {
                let inner_rect = ui.max_rect();
                let total_w = inner_rect.width().max(0.0);
                let compact_hdr = total_w < 1140.0;
                let right_w = (if compact_hdr { 196.0_f32 } else { 308.0_f32 }).min(total_w * 0.44);
                let gap = 8.0;
                let left_w = (total_w - right_w - gap).max(0.0);

                let left_rect =
                    egui::Rect::from_min_size(inner_rect.min, Vec2::new(left_w, inner_rect.height()));
                let right_rect = egui::Rect::from_min_max(
                    egui::pos2(inner_rect.right() - right_w, inner_rect.top()),
                    inner_rect.max,
                );

                let left_resp = ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(left_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(left_rect.intersect(ui.clip_rect()));
                        ui.spacing_mut().item_spacing =
                            Vec2::new(if compact_hdr { 4.0 } else { 5.0 }, 2.0);

                        draw_brand_icon(ui, if compact_hdr { 18.0 } else { 20.0 });
                        ui.label(
                            RichText::new("SORALUS")
                                .size(if compact_hdr { 13.0 } else { 15.0 })
                                .strong()
                                .color(Color32::WHITE),
                        );

                        if ara.connected {
                            let role_tag = if compact_hdr {
                                "● ARA 2".to_string()
                            } else {
                                format!(
                                    "● ARA 2 ({}{}{})",
                                    if ara.roles.playback_renderer { "PB " } else { "" },
                                    if ara.roles.editor_renderer { "ER " } else { "" },
                                    if ara.roles.editor_view { "EV" } else { "" }
                                )
                            };
                            egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(72, 208, 128, 30))
                                .stroke(Stroke::new(1.0, Palette::ACCENT_GREEN))
                                .corner_radius(4.0)
                                .inner_margin(egui::Margin::symmetric(5, 1))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(role_tag.trim())
                                            .size(10.5)
                                            .color(Palette::ACCENT_GREEN)
                                            .strong(),
                                    )
                                    .on_hover_text(
                                        "ARA 2 synced with host DAW (Logic Pro / Cubase / Pro Tools)",
                                    );
                                });
                        } else if transfer_armed {
                            egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(255, 72, 72, 42))
                                .stroke(Stroke::new(1.0, Palette::PLAYHEAD))
                                .corner_radius(4.0)
                                .inner_margin(egui::Margin::symmetric(5, 1))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(if compact_hdr {
                                            "● REC"
                                        } else {
                                            "● TRANSFER REC"
                                        })
                                        .size(10.5)
                                        .color(Palette::PLAYHEAD)
                                        .strong(),
                                    );
                                });
                        } else {
                            egui::Frame::NONE
                                .fill(Color32::from_rgba_unmultiplied(238, 146, 62, 24))
                                .stroke(Stroke::new(1.0, Palette::ACCENT_ORANGE))
                                .corner_radius(4.0)
                                .inner_margin(egui::Margin::symmetric(5, 1))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(if compact_hdr {
                                            "○ INSERT"
                                        } else {
                                            "○ INSERT / LOCAL"
                                        })
                                        .size(10.5)
                                        .color(Palette::ACCENT_ORANGE)
                                        .strong(),
                                    )
                                    .on_hover_text(
                                        "Insert / Standalone mode (use Transfer in FL Studio or non-ARA DAW tracks)",
                                    );
                                });
                        }

                        if !ara.connected {
                            let trf_label = if transfer_armed {
                                if compact_hdr { "■ Stop" } else { "■ Finish" }
                            } else if compact_hdr {
                                "● Trf"
                            } else {
                                "● Transfer"
                            };
                            if ui
                                .selectable_label(
                                    transfer_armed,
                                    RichText::new(trf_label).color(if transfer_armed {
                                        Palette::PLAYHEAD
                                    } else {
                                        Color32::from_rgb(235, 238, 245)
                                    }),
                                )
                                .on_hover_text(
                                    "Capture vocals in real time from FL Studio or non-ARA DAW tracks",
                                )
                                .clicked()
                            {
                                if transfer_armed {
                                    self.finalize_transfer_capture(&shared);
                                } else {
                                    self.transfer_buf.clear();
                                    shared.set_transfer_armed(true);
                                    self.set_banner(
                                        "Transfer armed — press Play in your DAW to capture vocals"
                                            .to_string(),
                                    );
                                }
                            }

                            if ui
                                .add_enabled(
                                    !is_loading,
                                    egui::Button::new(if compact_hdr || total_w < 1240.0 {
                                        "Open"
                                    } else {
                                        "Open Vocal"
                                    }),
                                )
                                .on_hover_text("Load WAV, FLAC, MP3, OGG, or AIFF vocal track")
                                .clicked()
                            {
                                self.spawn_file_open_dialog(Arc::clone(&shared));
                            }

                            ui.add_enabled_ui(!is_loading, |ui| {
                                ui.menu_button("Demo", |ui| {
                                    if ui
                                        .button("Lead Vocal (Melodic)")
                                        .on_hover_text(
                                            "5-note sung vocal phrase (C4–C5) with vowel formants & breath",
                                        )
                                        .clicked()
                                    {
                                        shared.load_demo_melody();
                                        self.clear_selection();
                                        ui.close();
                                    }
                                    if ui
                                        .button("Vocal Harmony (DNA)")
                                        .on_hover_text(
                                            "3-part vocal harmony trio (C3–G3–E4) with overlapping vocal overtones",
                                        )
                                        .clicked()
                                    {
                                        shared.load_demo_vocal_harmony();
                                        self.clear_selection();
                                        ui.close();
                                    }
                                });
                            });

                            let playing = shared.is_standalone_playing();
                            let play_label = if compact_hdr {
                                if playing { "■" } else { "▶" }
                            } else if playing {
                                "■ Stop"
                            } else {
                                "▶ Play"
                            };
                            if ui
                                .button(play_label)
                                .on_hover_text("Standalone play/stop (Space)")
                                .clicked()
                            {
                                if playing {
                                    shared.send_audio_command(AudioCommand::StandaloneStop);
                                } else {
                                    shared.send_audio_command(AudioCommand::StandalonePlay);
                                }
                            }

                            if !compact_hdr
                                && ui.checkbox(&mut self.loop_enabled, "Loop").changed()
                            {
                                shared.send_audio_command(AudioCommand::StandaloneSetLoop {
                                    enabled: self.loop_enabled,
                                    start_samples: 0,
                                    end_samples: 0,
                                });
                            }

                            let bpm_resp = ui.add(
                                egui::DragValue::new(&mut self.standalone_bpm)
                                    .range(40.0..=240.0)
                                    .speed(0.5)
                                    .suffix(if compact_hdr { "" } else { " BPM" }),
                            );
                            if bpm_resp.changed() {
                                shared.set_standalone_tempo(self.standalone_bpm, 4, 4);
                            }
                        }

                        ui.menu_button(if compact_hdr { "⊞" } else { "View" }, |ui| {
                            if ui.button("Compact (800×440 — Pro Tools / FL)").clicked() {
                                let _ = state.request_resize(800, 440);
                                ui.close();
                            }
                            if ui.button("Lower Zone (1280×400 — Cubase / Logic)").clicked() {
                                let _ = state.request_resize(1280, 400);
                                ui.close();
                            }
                            if ui.button("Standard (1180×700)").clicked() {
                                let _ = state.request_resize(1180, 700);
                                ui.close();
                            }
                            if ui.button("Large Studio (1500×860)").clicked() {
                                let _ = state.request_resize(1500, 860);
                                ui.close();
                            }
                        });

                        if ui
                            .add(
                                egui::Button::new(if compact_hdr { "Prf" } else { "Prefs" })
                                    .selected(self.preferences_modal.is_open()),
                            )
                            .on_hover_text("Preferences → Shortcuts (customize Editing & Note Separation keys)")
                            .clicked()
                        {
                            self.about_modal.close();
                            self.preferences_modal.toggle();
                        }

                        if ui
                            .add(
                                egui::Button::new(if compact_hdr { "?" } else { "About" })
                                    .selected(self.about_modal.is_open()),
                            )
                            .on_hover_text(format!("About Soralus v{}", env!("CARGO_PKG_VERSION")))
                            .clicked()
                        {
                            self.preferences_modal.close();
                            self.about_modal.toggle();
                        }

                        ui.min_rect().right()
                    },
                );

                // Right side of Header: Input Type (Voice / Alto-Tenor / Soprano / Low Male) + Vocal Mode
                let right_resp = ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(right_rect)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
                        ui.spacing_mut().item_spacing = Vec2::new(5.0, 2.0);

                        // Vocal Mode selector (Lead / Rhythm / DNA)
                        let mut next_algo = current_algo;
                        if compact_hdr {
                            egui::ComboBox::from_id_salt("soralus_algo_combo")
                                .width(68.0)
                                .selected_text(current_algo.short_label())
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut next_algo,
                                        AlgorithmMode::Melodic,
                                        "Lead",
                                    );
                                    ui.selectable_value(
                                        &mut next_algo,
                                        AlgorithmMode::Percussive,
                                        "Rhythm",
                                    );
                                    ui.selectable_value(
                                        &mut next_algo,
                                        AlgorithmMode::PolyphonicDna,
                                        "DNA",
                                    );
                                });
                        } else {
                            ui.selectable_value(&mut next_algo, AlgorithmMode::PolyphonicDna, "DNA")
                                .on_hover_text(
                                    "Vocal Harmony (DNA): separates overlapping vocal harmonies & choir stacks",
                                );
                            ui.selectable_value(
                                &mut next_algo,
                                AlgorithmMode::Percussive,
                                "Rhythm",
                            )
                            .on_hover_text(
                                "Vocal Rhythm / Rap: transient-preserving slicing for rap, beatbox & ad-libs",
                            );
                            ui.selectable_value(&mut next_algo, AlgorithmMode::Melodic, "Lead")
                                .on_hover_text(
                                    "Lead Vocal: harmonic + sibilance/breath separation & vocal formant modeling",
                                );
                        }
                        if next_algo != current_algo && !is_loading {
                            self.spawn_algorithm_change(Arc::clone(&shared), next_algo);
                        }

                        // Vocal Input Type selector (Voice / Alto-Tenor / Soprano / Low Male)
                        let mut next_input = current_input;
                        egui::ComboBox::from_id_salt("soralus_input_type_combo")
                            .width(if compact_hdr { 86.0 } else { 96.0 })
                            .selected_text(current_input.label())
                            .show_ui(ui, |ui| {
                                for variant in [
                                    VocalInputType::Voice,
                                    VocalInputType::AltoTenor,
                                    VocalInputType::Soprano,
                                    VocalInputType::LowMale,
                                ] {
                                    let (lo, hi) = variant.frequency_range_hz();
                                    ui.selectable_value(&mut next_input, variant, variant.label())
                                        .on_hover_text(format!(
                                            "Detector range: {lo:.0}–{hi:.0} Hz"
                                        ));
                                }
                            });
                        if !compact_hdr {
                            ui.label(
                                RichText::new("Input")
                                    .size(11.0)
                                    .color(Palette::TEXT_MUTED),
                            )
                            .on_hover_text(
                                "Input Type: sets the vocal pitch-detector range to prevent octave glitches & room rumble",
                            );
                        }
                        if next_input != current_input && !is_loading {
                            self.spawn_input_type_change(Arc::clone(&shared), next_input);
                        }
                    },
                );

                #[cfg(test)]
                {
                    self.last_header_metrics = Some(HeaderLayoutMetrics {
                        left_content_right: left_resp.inner,
                        left_col_right: left_rect.right(),
                        right_col_left: right_resp.response.rect.left(),
                        right_col_right: right_resp.response.rect.right(),
                        panel_inner_right: inner_rect.right(),
                    });
                }
                #[cfg(not(test))]
                let _ = (left_resp, right_resp);
            });

        // --- Band 2: Edit Tools & Core Pitch-Correction Knob Deck ---
        egui::Panel::top("soralus_knob_deck")
            .exact_size(KNOB_DECK_HEIGHT)
            .frame(
                egui::Frame::NONE
                    .fill(Palette::BG_DECK)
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
                let compact_tools = left_w < 430.0;

                let left_rect =
                    egui::Rect::from_min_size(inner_rect.min, Vec2::new(left_w, inner_h));
                let master_rect = egui::Rect::from_min_max(
                    egui::pos2(inner_rect.right() - master_w, inner_rect.top()),
                    egui::pos2(inner_rect.right(), inner_rect.top() + inner_h),
                );

                let divider_x = f32::midpoint(left_rect.right(), master_rect.left());
                ui.painter().line_segment(
                    [
                        egui::pos2(divider_x, inner_rect.top() + 4.0),
                        egui::pos2(divider_x, inner_rect.bottom() - 4.0),
                    ],
                    Stroke::new(1.0, Palette::BORDER),
                );

                let left_resp = ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(left_rect)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    |ui| {
                        ui.set_clip_rect(left_rect.intersect(ui.clip_rect()));
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);

                        // Mini-row A: Note manipulation tools (1–4)
                        let row1 = ui.allocate_ui_with_layout(
                            Vec2::new(left_w, 36.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing =
                                    Vec2::new(if compact_tools { 4.0 } else { 7.0 }, 4.0);
                                if !compact_tools {
                                    ui.label(
                                        RichText::new("Tools")
                                            .size(11.0)
                                            .color(Palette::TEXT_MUTED),
                                    );
                                }
                                ui.selectable_value(
                                    &mut self.tool,
                                    EditTool::Pitch,
                                    if compact_tools { "Pit" } else { "Pitch" },
                                )
                                .on_hover_text("Pitch tool (1) — drag vertically; Alt for fine cents");
                                ui.selectable_value(
                                    &mut self.tool,
                                    EditTool::Timing,
                                    if compact_tools { "Tim" } else { "Timing" },
                                )
                                .on_hover_text("Timing tool (2) — drag horizontally");
                                ui.selectable_value(
                                    &mut self.tool,
                                    EditTool::Gain,
                                    if compact_tools { "Gn" } else { "Gain" },
                                )
                                .on_hover_text("Gain tool (3) — drag vertically for note dB trim");
                                ui.selectable_value(
                                    &mut self.tool,
                                    EditTool::Formant,
                                    if compact_tools { "Fmt" } else { "Formant" },
                                )
                                .on_hover_text(
                                    "Formant tool (4) — shift per-note vocal tract resonance independently of pitch",
                                );

                                // Note Separation Tool + Separation Type sub-tool switcher (F6 / F6×2)
                                let sep_active = matches!(
                                    self.tool,
                                    EditTool::NoteSeparation | EditTool::SeparationType
                                );
                                let sep_label = match (self.tool, compact_tools) {
                                    (EditTool::SeparationType, true) => "Typ",
                                    (EditTool::SeparationType, false) => "Sep Type",
                                    (_, true) => "Sep",
                                    (_, false) => "Separate",
                                };
                                let sep_tip = format!(
                                    "Note Separation Tool ({}) — double-click inside note to split, drag separation to move, double-click separation to remove.\nPress {} twice quickly (or open ▾) for Separation Type Tool.",
                                    self.shortcuts.binding_display(
                                        preferences::ShortcutAction::ToolNoteSeparation
                                    ),
                                    self.shortcuts.binding_display(
                                        preferences::ShortcutAction::ToolNoteSeparation
                                    ),
                                );
                                if ui
                                    .selectable_label(sep_active, sep_label)
                                    .on_hover_text(sep_tip)
                                    .clicked()
                                {
                                    self.tool = match self.tool {
                                        EditTool::NoteSeparation => EditTool::SeparationType,
                                        _ => EditTool::NoteSeparation,
                                    };
                                }
                                ui.menu_button("▾", |ui| {
                                    let sep_key = self.shortcuts.binding_display(
                                        preferences::ShortcutAction::ToolNoteSeparation,
                                    );
                                    let type_key = self.shortcuts.binding_display(
                                        preferences::ShortcutAction::ToolSeparationType,
                                    );
                                    if ui
                                        .selectable_label(
                                            self.tool == EditTool::NoteSeparation,
                                            format!("Note Separation ({sep_key})"),
                                        )
                                        .clicked()
                                    {
                                        self.tool = EditTool::NoteSeparation;
                                        ui.close();
                                    }
                                    if ui
                                        .selectable_label(
                                            self.tool == EditTool::SeparationType,
                                            format!("Separation Type ({type_key})"),
                                        )
                                        .clicked()
                                    {
                                        self.tool = EditTool::SeparationType;
                                        ui.close();
                                    }
                                })
                                .response
                                .on_hover_text("Switch between Note Separation & Separation Type sub-tool");
                                ui.min_rect().right()
                            },
                        );

                        // Mini-row B: Snap, Follow, Reset, and active vocal frequency range readout
                        let row2 = ui.allocate_ui_with_layout(
                            Vec2::new(left_w, 34.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing =
                                    Vec2::new(if compact_tools { 4.0 } else { 7.0 }, 4.0);
                                ui.checkbox(&mut self.snap_semitone, "Snap")
                                    .on_hover_text("Snap pitch drags to semitones (hold Alt to bypass)");
                                ui.checkbox(
                                    &mut self.follow_playhead,
                                    if compact_tools { "Flw" } else { "Follow" },
                                )
                                .on_hover_text("Auto-scroll piano roll to follow playhead");
                                if ui
                                    .button(if compact_tools { "Rst" } else { "Reset" })
                                    .on_hover_text("Reset all note blob edits")
                                    .clicked()
                                {
                                    shared.reset_all_edits();
                                }
                                let (lo, hi) = current_input.frequency_range_hz();
                                ui.label(
                                    RichText::new(format!("{lo:.0}–{hi:.0}Hz"))
                                        .size(10.0)
                                        .color(Palette::TEXT_MUTED),
                                )
                                .on_hover_text(format!(
                                    "Active {} vocal detector range",
                                    current_input.label()
                                ));
                                ui.min_rect().right()
                            },
                        );

                        (row1.inner, row2.inner)
                    },
                );

                // Right Core Pitch-Correction Knob Deck:
                // Retune Speed | Humanize | Flex-Tune | Pitch Center | Formant (Throat) | Out | L/R Meter
                let master_resp = ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(master_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(master_rect.intersect(ui.clip_rect()));
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);

                        let retune_r = param_knob(ui, state, P::retune_speed_param_id(), "Retune")
                            .on_hover_text(
                                "Retune Speed (0–400 ms): 0–15 ms hard-tune snap • 20–50 ms pop/R&B • 60–150+ ms transparent",
                            );
                        let human_r = param_knob(ui, state, P::humanize_param_id(), "Human")
                            .on_hover_text(
                                "Humanize (0–100%): keeps fast onset landing while slowing correction on sustained vibrato",
                            );
                        let flex_r = param_knob(ui, state, P::flex_tune_param_id(), "Flex")
                            .on_hover_text(
                                "Flex-Tune / Natural Vibrato (0–100%): lets natural vocal vibrato & bends swing above/below target",
                            );
                        let center_r =
                            param_knob(ui, state, P::pitch_correction_param_id(), "Center")
                                .on_hover_text(
                                    "Pitch Center (0–100%): overall vocal pitch-correction pull strength",
                                );
                        let fmt_r = param_knob(ui, state, P::formant_shift_param_id(), "Formant")
                            .on_hover_text(
                                "Formant / Throat Length (-12 to +12 st): shifts vocal tract resonance independently of pitch",
                            );
                        let out_r = param_knob(ui, state, P::output_gain_param_id(), "Out")
                            .on_hover_text("Master output trim (dB)");
                        let meter_r = level_meter(
                            ui,
                            state,
                            &[P::meter_left_id(), P::meter_right_id()],
                            72.0,
                        );
                        let _ = P::bypass_param_id();
                        retune_r
                            .rect
                            .bottom()
                            .max(human_r.rect.bottom())
                            .max(flex_r.rect.bottom())
                            .max(center_r.rect.bottom())
                            .max(fmt_r.rect.bottom())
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
            .exact_size(40.0)
            .frame(
                egui::Frame::NONE
                    .fill(Palette::BG_PANEL)
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .stroke(Stroke::new(1.0, Palette::BORDER)),
            )
            .show(ui, |ui| {
                let metrics = inspector::draw_inspector_bar(
                    self,
                    ui,
                    &shared,
                    &ara,
                    pitch_center,
                    global_formant,
                );
                #[cfg(test)]
                {
                    self.last_inspector_metrics = Some(metrics);
                }
                #[cfg(not(test))]
                let _ = metrics;
            });

        // --- Main workspace: Dual Timeframe Ruler + Piano Roll Blob Canvas + Timeframe Overview ---
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Palette::BG_DARK))
            .show(ui, |ui| {
                let workspace_rect = ui.max_rect();
                ui.spacing_mut().item_spacing.y = 0.0;
                ruler::draw_tempo_ruler(self, ui, &shared);
                piano_roll::draw_piano_roll(self, ui, &shared, pitch_center, global_formant);
                ruler::draw_timeframe_overview(self, ui, &shared);

                if let Some(progress) = loading_progress.as_ref() {
                    draw_loading_overlay(ui, workspace_rect, progress);
                }
            });

        if self.about_modal.is_open() {
            about::draw_about_modal(self, ui.ctx(), &ara);
        }
        if self.preferences_modal.is_open() {
            preferences::draw_preferences_modal(self, ui.ctx());
        }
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
        #[param(name = "Center", range = "linear(0, 1)", default = 0.0, unit = "%")]
        pitch_correction: FloatParam,
        #[param(
            name = "Retune Speed",
            range = "linear(0, 400)",
            default = 40.0,
            unit = "ms"
        )]
        retune_speed: FloatParam,
        #[param(name = "Humanize", range = "linear(0, 1)", default = 0.35, unit = "%")]
        humanize: FloatParam,
        #[param(name = "Flex-Tune", range = "linear(0, 1)", default = 0.25, unit = "%")]
        flex_tune: FloatParam,
        #[param(
            name = "Formant Shift",
            range = "linear(-12, 12)",
            default = 0.0,
            unit = "st"
        )]
        formant_shift: FloatParam,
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
        fn retune_speed_param_id() -> u32 {
            u32::from(TestUiParamsParamId::RetuneSpeed)
        }
        fn humanize_param_id() -> u32 {
            u32::from(TestUiParamsParamId::Humanize)
        }
        fn flex_tune_param_id() -> u32 {
            u32::from(TestUiParamsParamId::FlexTune)
        }
        fn formant_shift_param_id() -> u32 {
            u32::from(TestUiParamsParamId::FormantShift)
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
        let hdr = editor.last_header_metrics.expect("header metrics recorded");
        assert!(
            hdr.left_content_right <= hdr.left_col_right + 0.5,
            "[{label}] header left controls overflow: content_right={} > left_col_right={}",
            hdr.left_content_right,
            hdr.left_col_right
        );
        assert!(
            hdr.right_col_left >= hdr.left_col_right,
            "[{label}] header right controls overlap left: right_left={} < left_right={}",
            hdr.right_col_left,
            hdr.left_col_right
        );
        assert!(
            hdr.right_col_right <= hdr.panel_inner_right + 0.5,
            "[{label}] header right controls clip edge: right={} > inner_right={}",
            hdr.right_col_right,
            hdr.panel_inner_right
        );

        let tb = editor
            .last_toolbar_metrics
            .expect("toolbar metrics recorded");
        assert!(
            tb.row1_content_right <= tb.left_col_right + 0.5,
            "[{label}] deck row 1 overflows left column: content_right={} > left_col_right={}",
            tb.row1_content_right,
            tb.left_col_right
        );
        assert!(
            tb.row2_content_right <= tb.left_col_right + 0.5,
            "[{label}] deck row 2 overflows left column: content_right={} > left_col_right={}",
            tb.row2_content_right,
            tb.left_col_right
        );
        assert!(
            tb.master_col_left >= tb.left_col_right,
            "[{label}] knob deck overlaps left column: master_left={} < left_col_right={}",
            tb.master_col_left,
            tb.left_col_right
        );
        assert!(
            tb.master_col_right <= tb.panel_inner_right + 0.5,
            "[{label}] knob deck clips right edge: master_right={} > inner_right={}",
            tb.master_col_right,
            tb.panel_inner_right
        );
        assert!(
            tb.master_content_bottom <= tb.panel_inner_bottom + 0.5,
            "[{label}] knob deck knobs clip bottom: bottom={} > inner_bottom={}",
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
    fn renders_all_major_daw_viewports_with_zero_overlap_or_clipping() {
        let daw_viewports = [
            ("min-protools-fl", MIN_EDITOR_SIZE),
            ("compact-wrapper", (960, 520)),
            ("compact-threshold", (1140, 520)),
            ("full-header-edge", (1160, 520)),
            ("cubase-logic-lower-zone", (1440, 380)),
            ("default-studio", DEFAULT_EDITOR_SIZE),
        ];

        for (tag, size) in daw_viewports {
            let params = Arc::new(TestUiParams::new());
            let mut editor = SoralusEditorUi::new();

            // 1. Empty insert/standalone mode
            run_headless_frame(&mut editor, &params, size);
            assert_no_overlap_or_clipping(&editor, &format!("{tag}-empty"));

            // 2. FL Studio Transfer-armed state
            params.shared.set_transfer_armed(true);
            run_headless_frame(&mut editor, &params, size);
            assert_no_overlap_or_clipping(&editor, &format!("{tag}-transfer-armed"));
            params.shared.set_transfer_armed(false);

            // 3. Loaded DNA vocal harmony + selected note inspector (Formant + Mute visible)
            params.shared.load_demo_vocal_harmony();
            let mod_id = params
                .shared
                .read_document(|d| *d.modifications.keys().next().unwrap());
            editor.selected = Some((mod_id, 1));
            run_headless_frame(&mut editor, &params, size);
            assert_no_overlap_or_clipping(&editor, &format!("{tag}-selected-dna"));

            // 4. ARA 2 connected (Logic Pro / Cubase / Pro Tools) with long session title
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
            run_headless_frame(&mut editor, &params, size);
            assert_no_overlap_or_clipping(&editor, &format!("{tag}-ara-selected"));

            // 5. Active loading / analysis progress bar overlay
            params
                .shared
                .set_loading_progress("Analyzing my voice.wav…", 0.62);
            run_headless_frame(&mut editor, &params, size);
            assert_no_overlap_or_clipping(&editor, &format!("{tag}-loading"));
            params.shared.clear_loading_progress();

            // 6. About modal open over viewport
            editor.about_modal = about::AboutModalState::Open;
            run_headless_frame(&mut editor, &params, size);
            assert_no_overlap_or_clipping(&editor, &format!("{tag}-about-open"));
            editor.about_modal.close();

            // 7. Note Separation Tool + multi-selection + Preferences modal open
            editor.tool = EditTool::NoteSeparation;
            editor.select_many([(mod_id, 1), (mod_id, 2)]);
            run_headless_frame(&mut editor, &params, size);
            assert_no_overlap_or_clipping(&editor, &format!("{tag}-sep-tool-multi-sel"));

            editor.tool = EditTool::SeparationType;
            editor.preferences_modal = preferences::PreferencesModalState::Open { capturing: None };
            run_headless_frame(&mut editor, &params, size);
            assert_no_overlap_or_clipping(&editor, &format!("{tag}-prefs-open"));
            editor.preferences_modal.close();
            editor.clear_selection();
        }
    }

    #[test]
    fn f6_single_press_selects_note_separation_and_double_press_selects_separation_type() {
        let mut editor = SoralusEditorUi::new();
        assert_eq!(editor.tool, EditTool::Pitch);

        let t0 = Instant::now();
        editor.trigger_note_separation_shortcut(t0);
        assert_eq!(editor.tool, EditTool::NoteSeparation);

        // Second press within 450ms switches to Separation Type sub-tool.
        editor.trigger_note_separation_shortcut(t0 + Duration::from_millis(180));
        assert_eq!(editor.tool, EditTool::SeparationType);

        // Pressing again returns to Note Separation Tool.
        editor.trigger_note_separation_shortcut(t0 + Duration::from_millis(800));
        assert_eq!(editor.tool, EditTool::NoteSeparation);
    }

    #[test]
    fn preferences_modal_shortcuts_default_rebind_and_escape_close() {
        let params = Arc::new(TestUiParams::new());
        let mut editor = SoralusEditorUi::new();
        assert_eq!(
            editor
                .shortcuts
                .binding_display(preferences::ShortcutAction::ToolNoteSeparation),
            "F6"
        );
        assert_eq!(
            editor
                .shortcuts
                .binding_display(preferences::ShortcutAction::ToolSeparationType),
            "F6×2"
        );

        editor.shortcuts.set_binding(
            preferences::ShortcutAction::ToolSeparationType,
            preferences::ShortcutBinding {
                key: egui::Key::F7,
                shift: false,
                ctrl_or_cmd: false,
                alt: false,
            },
        );
        assert_eq!(
            editor
                .shortcuts
                .binding_display(preferences::ShortcutAction::ToolSeparationType),
            "F7"
        );
        editor.shortcuts = preferences::ShortcutPreferences::default();
        assert_eq!(
            editor
                .shortcuts
                .binding_display(preferences::ShortcutAction::ToolSeparationType),
            "F6×2"
        );

        // Preferences modal closes on Escape and blocks tool shortcuts while open.
        editor.preferences_modal = preferences::PreferencesModalState::Open { capturing: None };
        let ctx = make_styled_context();
        let plugin_ctx = PluginContext::new(Arc::new(DummyBridge), Arc::clone(&params));
        let esc_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(1180.0, 700.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: Some(egui::Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..egui::RawInput::default()
        };
        let mut out = ctx.run_ui(esc_input, |ui| {
            editor.ui(ui, &plugin_ctx);
        });
        out.textures_delta.clear();
        assert!(!editor.preferences_modal.is_open());
    }

    #[test]
    fn about_modal_closes_on_escape_and_blocks_daw_shortcuts() {
        let params = Arc::new(TestUiParams::new());
        let mut editor = SoralusEditorUi::new();
        editor.about_modal = about::AboutModalState::Open;
        editor.tool = EditTool::Pitch;

        let ctx = make_styled_context();
        let plugin_ctx = PluginContext::new(Arc::new(DummyBridge), Arc::clone(&params));

        // While About is open, pressing '2' should not switch edit tools.
        let key_2_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(1180.0, 700.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Num2,
                physical_key: Some(egui::Key::Num2),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..egui::RawInput::default()
        };
        let mut out = ctx.run_ui(key_2_input, |ui| {
            editor.ui(ui, &plugin_ctx);
        });
        out.textures_delta.clear();
        assert!(editor.about_modal.is_open());
        assert_eq!(editor.tool, EditTool::Pitch);

        // Pressing Escape closes the About modal.
        let esc_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(1180.0, 700.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: Some(egui::Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..egui::RawInput::default()
        };
        let mut out = ctx.run_ui(esc_input, |ui| {
            editor.ui(ui, &plugin_ctx);
        });
        out.textures_delta.clear();
        assert!(!editor.about_modal.is_open());
    }

    #[test]
    fn cursor_anchored_horizontal_and_vertical_zoom_preserve_anchor() {
        let mut editor = SoralusEditorUi::new();
        editor.scroll_seconds = 1.5;
        editor.px_per_second = 160.0;
        let anchor_x = 240.0_f32;
        let orig_time =
            editor.scroll_seconds + f64::from(anchor_x) / f64::from(editor.px_per_second);

        editor.zoom_horizontal_at(1.5, anchor_x);
        let after_in_time =
            editor.scroll_seconds + f64::from(anchor_x) / f64::from(editor.px_per_second);
        assert!(
            (after_in_time - orig_time).abs() < 1e-4,
            "horizontal zoom in drifted anchor time: {orig_time} -> {after_in_time}"
        );

        editor.zoom_horizontal_at(0.5, anchor_x);
        let after_out_time =
            editor.scroll_seconds + f64::from(anchor_x) / f64::from(editor.px_per_second);
        assert!(
            (after_out_time - orig_time).abs() < 1e-4,
            "horizontal zoom out drifted anchor time: {orig_time} -> {after_out_time}"
        );

        editor.top_midi = 80.0;
        editor.px_per_semitone = 20.0;
        let anchor_y = 120.0_f32;
        let orig_midi = editor.top_midi - anchor_y / editor.px_per_semitone;
        editor.zoom_vertical_at(1.4, anchor_y);
        let after_midi = editor.top_midi - anchor_y / editor.px_per_semitone;
        assert!(
            (after_midi - orig_midi).abs() < 1e-4,
            "vertical pitch zoom drifted anchor MIDI: {orig_midi} -> {after_midi}"
        );
    }

    #[test]
    fn timeframe_formatting_and_step_selection_stay_non_overlapping() {
        assert_eq!(ruler::format_timecode(0.0, false), "0:00.0");
        assert_eq!(ruler::format_timecode(12.5, false), "0:12.5");
        assert_eq!(ruler::format_timecode(65.25, true), "1:05.25");

        for pps in [30.0_f32, 60.0, 120.0, 240.0, 600.0, 1400.0] {
            let (major, minor) = ruler::choose_time_step(pps);
            assert!(major > 0.0 && minor > 0.0 && minor <= major);
            assert!(
                major as f32 * pps >= 52.0,
                "major timeframe labels too tight at {pps} px/s: step={major}s"
            );
        }
    }

    #[test]
    fn enter_key_returns_playhead_and_scroll_to_beginning() {
        let params = Arc::new(TestUiParams::new());
        params.shared.load_demo_melody();
        params.shared.seek_playhead(48_000);
        // Drain the seek command from setup so we can assert Enter enqueues Seek(0).
        while params.shared.pop_audio_command().is_some() {}

        let mut editor = SoralusEditorUi::new();
        editor.scroll_seconds = 4.25;

        let ctx = make_styled_context();
        let plugin_ctx = PluginContext::new(Arc::new(DummyBridge), Arc::clone(&params));
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(1180.0, 700.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: Some(egui::Key::Enter),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            editor.ui(ui, &plugin_ctx);
        });
        output.textures_delta.clear();

        assert_eq!(params.shared.playhead_samples(), 0);
        assert!(editor.scroll_seconds.abs() < 1e-6);
        assert!(matches!(
            params.shared.pop_audio_command(),
            Some(AudioCommand::StandaloneSeek(0))
        ));
    }
}

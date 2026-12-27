use crate::ruler::{KEYBOARD_W, TIMEFRAME_BAR_H, choose_time_step, format_timecode};
use crate::{DragOrigin, Palette, SoralusEditorUi, TimeframeMode};
use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use soralus_core::{
    AlgorithmMode, AudioModificationId, AudioSourceData, BlobKind, EditTool, NoteBlob,
    NoteBlobEdit, SibilanceSpan, SoralusSharedState, TempoMap, midi_to_note_name,
};
use std::fmt::Write as _;
use std::sync::Arc;

#[derive(Clone)]
struct RenderableRegion {
    mod_id: AudioModificationId,
    start_sec: f64,
    duration_sec: f64,
    mod_offset_sec: f64,
    sample_rate: f64,
    peaks: Arc<Vec<(f32, f32)>>,
    sibilance_regions: Vec<SibilanceSpan>,
    blobs: Vec<NoteBlob>,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn draw_piano_roll(
    editor: &mut SoralusEditorUi,
    ui: &mut egui::Ui,
    shared: &SoralusSharedState,
    pitch_center: f32,
    global_formant: f32,
) {
    let raw_avail = ui.available_size();
    let available = Vec2::new(
        raw_avail.x.max(200.0),
        (raw_avail.y - TIMEFRAME_BAR_H).max(96.0),
    );
    let (rect, response) = ui.allocate_exact_size(available, Sense::click_and_drag());

    let keyboard_rect = Rect::from_min_size(rect.min, Vec2::new(KEYBOARD_W, rect.height()));
    let canvas_rect = Rect::from_min_max(Pos2::new(rect.min.x + KEYBOARD_W, rect.min.y), rect.max);
    editor.last_canvas_width = canvas_rect.width().max(120.0);
    editor.last_canvas_height = canvas_rect.height().max(96.0);

    // Universal DAW cursor-anchored zoom & pan:
    // - Trackpad pinch -> cursor-anchored horizontal time zoom
    // - Cmd/Ctrl/Alt + Shift + Scroll -> cursor-anchored vertical pitch zoom
    // - Cmd/Ctrl/Alt + Scroll -> cursor-anchored horizontal time zoom
    // - Shift + Scroll -> horizontal pan
    // - Plain scroll -> vertical pitch pan & horizontal timeline pan
    if response.hovered() {
        let hover_pos = ui.input(|i| i.pointer.hover_pos());
        let anchor_x = hover_pos.map_or(canvas_rect.width() * 0.5, |p| {
            (p.x - canvas_rect.min.x).clamp(0.0, canvas_rect.width())
        });
        let anchor_y = hover_pos.map_or(canvas_rect.height() * 0.5, |p| {
            (p.y - canvas_rect.min.y).clamp(0.0, canvas_rect.height())
        });

        let pinch = ui.input(egui::InputState::zoom_delta);
        if (pinch - 1.0).abs() > 1e-3 {
            editor.zoom_horizontal_at(pinch.clamp(0.75, 1.35), anchor_x);
        }

        let scroll = ui.input(|i| i.smooth_scroll_delta);
        let zoom_mod = ui.input(|i| i.modifiers.command || i.modifiers.ctrl || i.modifiers.alt);
        let shift_mod = ui.input(|i| i.modifiers.shift);
        if zoom_mod && shift_mod && scroll.y.abs() > 0.1 {
            let factor = (1.0 + scroll.y * 0.004).clamp(0.75, 1.35);
            editor.zoom_vertical_at(factor, anchor_y);
        } else if zoom_mod && scroll.y.abs() > 0.1 {
            let factor = (1.0 + scroll.y * 0.004).clamp(0.75, 1.35);
            editor.zoom_horizontal_at(factor, anchor_x);
        } else if shift_mod && scroll.y.abs() > 0.1 {
            editor.scroll_seconds = (editor.scroll_seconds
                - f64::from(scroll.y) / f64::from(editor.px_per_second))
            .max(0.0);
        } else {
            if scroll.y.abs() > 0.1 {
                editor.top_midi =
                    (editor.top_midi + scroll.y / editor.px_per_semitone * 0.5).clamp(48.0, 108.0);
            }
            if scroll.x.abs() > 0.1 {
                editor.scroll_seconds = (editor.scroll_seconds
                    - f64::from(scroll.x) / f64::from(editor.px_per_second))
                .max(0.0);
            }
        }
    }

    // Snapshot lightweight region & blob views once per frame
    let (tempo_map, regions) = shared.read_document(|doc| {
        let mut out = Vec::with_capacity(doc.regions.len());
        for region in doc.regions.values() {
            let Some(m) = doc.modifications.get(&region.modification_id) else {
                continue;
            };
            let Some(src) = doc.sources.get(&m.source_id) else {
                continue;
            };
            out.push(RenderableRegion {
                mod_id: m.id,
                start_sec: region.start_in_playback_seconds,
                duration_sec: region.duration_in_playback_seconds,
                mod_offset_sec: region.start_in_modification_seconds,
                sample_rate: src.sample_rate,
                peaks: Arc::clone(&src.peak_cache),
                sibilance_regions: src.sibilance_regions.clone(),
                blobs: doc.effective_blobs_for_modification(m.id),
            });
        }
        (doc.tempo_map.clone(), out)
    });

    let painter = ui.painter_at(rect);
    let canvas_painter = ui.painter_at(canvas_rect);

    draw_pitch_lanes_and_keyboard(
        editor,
        &painter,
        &canvas_painter,
        keyboard_rect,
        canvas_rect,
    );
    if editor.timeframe_mode == TimeframeMode::TimeOnly {
        draw_timeframe_grid(editor, &canvas_painter, canvas_rect);
    } else {
        draw_beat_grid(editor, &canvas_painter, canvas_rect, &tempo_map);
    }

    // Draw background waveforms, sibilance/unpitched regions & interactive note blobs.
    // For overlapping polyphonic DNA blobs, pick the blob whose vertical center is closest to pointer.
    let mut hit_blob: Option<(AudioModificationId, NoteBlob, f64, f32)> = None;
    let pointer_pos = response
        .interact_pointer_pos()
        .or_else(|| ui.input(|i| i.pointer.hover_pos()));

    for reg in &regions {
        draw_sibilance_regions(editor, &canvas_painter, canvas_rect, reg);
        draw_region_waveform(editor, &canvas_painter, canvas_rect, reg);

        for blob in &reg.blobs {
            let blob_rect = blob_screen_rect(editor, canvas_rect, reg, blob);
            if blob_rect.max.x < canvas_rect.min.x || blob_rect.min.x > canvas_rect.max.x {
                continue;
            }
            if let Some(p) = pointer_pos
                && blob_rect.expand(4.0).contains(p)
            {
                let dist_y = (p.y - blob_rect.center().y).abs();
                let better = hit_blob.as_ref().is_none_or(|prev| dist_y < prev.3);
                if better {
                    hit_blob = Some((reg.mod_id, blob.clone(), reg.sample_rate, dist_y));
                }
            }
            let is_selected = editor.selected == Some((reg.mod_id, blob.id));
            draw_note_blob(
                editor,
                &canvas_painter,
                canvas_rect,
                reg,
                blob,
                blob_rect,
                is_selected,
            );
        }
    }

    if response.secondary_clicked() {
        editor.context_blob = hit_blob.as_ref().map(|(m, b, _, _)| (*m, b.id));
        if let Some(sel) = editor.context_blob {
            editor.selected = Some(sel);
        }
    }

    // Right-click DAW context menu (familiar across Logic Pro, Pro Tools, Cubase, FL Studio)
    response.context_menu(|ui| {
        if let Some((mod_id, blob_id)) = editor.context_blob
            && let Some(mut blob) = shared.read_document(|doc| {
                doc.effective_blobs_for_modification(mod_id)
                    .into_iter()
                    .find(|b| b.id == blob_id)
            })
        {
            ui.label(
                egui::RichText::new(format!(
                    "Note {} ({:?})",
                    midi_to_note_name(blob.effective_midi()),
                    blob.kind
                ))
                .strong(),
            );
            ui.separator();
            if ui.button("Snap to Semitone (S)").clicked() {
                blob.snap_to_nearest_semitone();
                shared.upsert_blob_edit(mod_id, blob.to_edit());
                shared.audition_blob(mod_id, blob_id, pitch_center, global_formant);
                ui.close();
            }
            let mute_label = if blob.muted {
                "Unmute Note (M)"
            } else {
                "Mute Note (M)"
            };
            if ui.button(mute_label).clicked() {
                blob.muted = !blob.muted;
                shared.upsert_blob_edit(mod_id, blob.to_edit());
                ui.close();
            }
            if ui.button("Reset Note (Del)").clicked() {
                blob.reset_edits();
                shared.upsert_blob_edit(mod_id, blob.to_edit());
                ui.close();
            }
            ui.separator();
        }
        ui.menu_button("Edit Tool", |ui| {
            if ui.button("1  Pitch").clicked() {
                editor.tool = EditTool::Pitch;
                ui.close();
            }
            if ui.button("2  Timing").clicked() {
                editor.tool = EditTool::Timing;
                ui.close();
            }
            if ui.button("3  Gain").clicked() {
                editor.tool = EditTool::Gain;
                ui.close();
            }
            if ui.button("4  Formant").clicked() {
                editor.tool = EditTool::Formant;
                ui.close();
            }
        });
        ui.menu_button("Vocal Mode", |ui| {
            for (mode, label) in [
                (AlgorithmMode::Melodic, "Lead Vocal (Melodic)"),
                (AlgorithmMode::Percussive, "Vocal Rhythm / Rap (Percussive)"),
                (AlgorithmMode::PolyphonicDna, "Vocal Harmony (DNA)"),
            ] {
                if ui.button(label).clicked() {
                    shared.set_algorithm_mode(mode);
                    editor.selected = None;
                    ui.close();
                }
            }
        });
    });

    // Handle pointer interactions (select, double-click snap, drag pitch/timing/gain/formant)
    let hit_clean = hit_blob.map(|(m, b, sr, _)| (m, b, sr));
    handle_blob_interaction(
        editor,
        ui,
        shared,
        &response,
        hit_clean,
        &regions,
        pitch_center,
        global_formant,
    );

    // Live vertical playhead line across the canvas
    let playhead_sec = shared.playhead_samples() as f64 / shared.sample_rate().max(1.0);
    let playhead_x =
        canvas_rect.min.x + ((playhead_sec - editor.scroll_seconds) as f32) * editor.px_per_second;
    if playhead_x >= canvas_rect.min.x && playhead_x <= canvas_rect.max.x {
        canvas_painter.line_segment(
            [
                Pos2::new(playhead_x, canvas_rect.min.y),
                Pos2::new(playhead_x, canvas_rect.max.y),
            ],
            Stroke::new(1.5, Palette::PLAYHEAD),
        );
    }

    // Subtle live timeframe + pitch badge at top-right of canvas when hovering
    if response.hovered()
        && let Some(p) = ui.input(|i| i.pointer.hover_pos())
        && canvas_rect.contains(p)
    {
        let hover_sec = (editor.scroll_seconds
            + f64::from(p.x - canvas_rect.min.x) / f64::from(editor.px_per_second))
        .max(0.0);
        let hover_midi = editor.top_midi - (p.y - canvas_rect.min.y) / editor.px_per_semitone;
        let badge = format!(
            "{}  •  {}",
            format_timecode(hover_sec, true),
            midi_to_note_name(hover_midi.round())
        );
        let badge_rect = Rect::from_min_size(
            Pos2::new(canvas_rect.max.x - 116.0, canvas_rect.min.y + 6.0),
            Vec2::new(110.0, 18.0),
        );
        canvas_painter.rect_filled(
            badge_rect,
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(16, 18, 26, 210),
        );
        canvas_painter.text(
            badge_rect.center(),
            Align2::CENTER_CENTER,
            badge,
            FontId::monospace(9.5),
            Color32::from_rgb(176, 208, 232),
        );
    }

    if shared.is_standalone_playing() || shared.is_daw_playing() {
        ui.ctx().request_repaint();
    }
}

fn midi_to_y(editor: &SoralusEditorUi, canvas_rect: Rect, midi: f32) -> f32 {
    canvas_rect.min.y + (editor.top_midi - midi) * editor.px_per_semitone
}

fn is_black_key(midi: i32) -> bool {
    matches!(midi.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

fn draw_pitch_lanes_and_keyboard(
    editor: &SoralusEditorUi,
    painter: &egui::Painter,
    canvas_painter: &egui::Painter,
    keyboard_rect: Rect,
    canvas_rect: Rect,
) {
    let min_midi = (editor.top_midi - canvas_rect.height() / editor.px_per_semitone).floor() as i32;
    let max_midi = editor.top_midi.ceil() as i32;

    for midi in min_midi..=max_midi {
        let y_top = midi_to_y(editor, canvas_rect, midi as f32 + 0.5);
        let y_bot = midi_to_y(editor, canvas_rect, midi as f32 - 0.5);
        let black = is_black_key(midi);

        let lane = Rect::from_min_max(
            Pos2::new(canvas_rect.min.x, y_top),
            Pos2::new(canvas_rect.max.x, y_bot),
        );
        canvas_painter.rect_filled(
            lane,
            0.0,
            if black {
                Palette::BG_LANE_BLACK
            } else {
                Palette::BG_LANE_WHITE
            },
        );
        canvas_painter.line_segment(
            [
                Pos2::new(canvas_rect.min.x, y_bot),
                Pos2::new(canvas_rect.max.x, y_bot),
            ],
            Stroke::new(
                if midi.rem_euclid(12) == 0 { 1.0 } else { 0.5 },
                if midi.rem_euclid(12) == 0 {
                    Palette::GRID_BAR
                } else {
                    Color32::from_rgb(32, 36, 46)
                },
            ),
        );

        let key_rect = Rect::from_min_max(
            Pos2::new(keyboard_rect.min.x, y_top),
            Pos2::new(keyboard_rect.max.x, y_bot),
        );
        let key_fill = if black {
            Color32::from_rgb(24, 26, 34)
        } else {
            Color32::from_rgb(212, 216, 226)
        };
        painter.rect_filled(key_rect, 0.0, key_fill);
        painter.line_segment(
            [key_rect.left_bottom(), key_rect.right_bottom()],
            Stroke::new(0.6, Palette::BORDER),
        );

        if midi.rem_euclid(12) == 0 {
            let label = midi_to_note_name(midi as f32);
            painter.text(
                Pos2::new(key_rect.max.x - 6.0, key_rect.center().y),
                Align2::RIGHT_CENTER,
                label,
                FontId::monospace(10.0),
                Color32::from_rgb(30, 34, 42),
            );
        }
    }

    painter.line_segment(
        [keyboard_rect.right_top(), keyboard_rect.right_bottom()],
        Stroke::new(1.0, Palette::BORDER),
    );
}

fn draw_timeframe_grid(editor: &SoralusEditorUi, painter: &egui::Painter, canvas_rect: Rect) {
    let start_sec = editor.scroll_seconds;
    let end_sec = start_sec + f64::from(canvas_rect.width()) / f64::from(editor.px_per_second);
    let (major_step, minor_step) = choose_time_step(editor.px_per_second);
    let first_minor = (start_sec / minor_step).floor().max(0.0) as i64;
    let last_minor = (end_sec / minor_step).ceil().max(0.0) as i64;
    let ratio = (major_step / minor_step).round().max(1.0) as i64;

    for idx in first_minor..=last_minor {
        let sec = idx as f64 * minor_step;
        let x = canvas_rect.min.x + ((sec - start_sec) as f32) * editor.px_per_second;
        if x < canvas_rect.min.x || x > canvas_rect.max.x {
            continue;
        }
        let is_major = idx % ratio == 0;
        painter.line_segment(
            [
                Pos2::new(x, canvas_rect.min.y),
                Pos2::new(x, canvas_rect.max.y),
            ],
            Stroke::new(
                if is_major { 1.0 } else { 0.5 },
                if is_major {
                    Palette::GRID_BAR
                } else {
                    Palette::GRID_BEAT
                },
            ),
        );
    }
}

fn draw_beat_grid(
    editor: &SoralusEditorUi,
    painter: &egui::Painter,
    canvas_rect: Rect,
    tempo_map: &TempoMap,
) {
    let start_sec = editor.scroll_seconds;
    let end_sec = start_sec + f64::from(canvas_rect.width()) / f64::from(editor.px_per_second);
    let start_beat = tempo_map.seconds_to_beats(start_sec).floor().max(0.0) as i64;
    let end_beat = tempo_map.seconds_to_beats(end_sec).ceil().max(0.0) as i64;
    let (num, _) = tempo_map.time_signature_at_beat(start_beat as f64);
    let beats_per_bar = i64::from(num.max(1));

    for beat in start_beat..=end_beat {
        let sec = tempo_map.beats_to_seconds(beat as f64);
        let x = canvas_rect.min.x + ((sec - start_sec) as f32) * editor.px_per_second;
        if x < canvas_rect.min.x || x > canvas_rect.max.x {
            continue;
        }
        let is_bar = beat % beats_per_bar == 0;
        painter.line_segment(
            [
                Pos2::new(x, canvas_rect.min.y),
                Pos2::new(x, canvas_rect.max.y),
            ],
            Stroke::new(
                if is_bar { 1.0 } else { 0.6 },
                if is_bar {
                    Palette::GRID_BAR
                } else {
                    Palette::GRID_BEAT
                },
            ),
        );
    }
}

/// Visualize detected sibilance / unpitched consonant spans ("S", "T", "K", breaths) kept at
/// natural pitch inside the residual bed.
fn draw_sibilance_regions(
    editor: &SoralusEditorUi,
    painter: &egui::Painter,
    canvas_rect: Rect,
    reg: &RenderableRegion,
) {
    if reg.sibilance_regions.is_empty() || reg.sample_rate <= 0.0 {
        return;
    }
    let sr = reg.sample_rate;
    for span in &reg.sibilance_regions {
        let t0 = reg.start_sec + span.start_sample as f64 / sr - reg.mod_offset_sec;
        let t1 = t0 + span.duration_samples as f64 / sr;
        let x0 = canvas_rect.min.x + ((t0 - editor.scroll_seconds) as f32) * editor.px_per_second;
        let x1 = canvas_rect.min.x + ((t1 - editor.scroll_seconds) as f32) * editor.px_per_second;
        if x1 < canvas_rect.min.x || x0 > canvas_rect.max.x {
            continue;
        }
        let band = Rect::from_min_max(
            Pos2::new(x0.max(canvas_rect.min.x), canvas_rect.min.y),
            Pos2::new(x1.min(canvas_rect.max.x), canvas_rect.max.y),
        );
        painter.rect_filled(band, 0.0, Palette::SIBILANCE);
        if band.width() > 14.0 {
            painter.text(
                Pos2::new(band.center().x, canvas_rect.min.y + 8.0),
                Align2::CENTER_TOP,
                "S",
                FontId::monospace(9.0),
                Color32::from_rgba_unmultiplied(170, 200, 245, 140),
            );
        }
    }
}

fn draw_region_waveform(
    editor: &SoralusEditorUi,
    painter: &egui::Painter,
    canvas_rect: Rect,
    reg: &RenderableRegion,
) {
    if reg.peaks.is_empty() || reg.sample_rate <= 0.0 {
        return;
    }
    let center_y = canvas_rect.center().y;
    let amp_scale = canvas_rect.height() * 0.22;
    let bucket_sec = AudioSourceData::PEAK_BUCKET_SAMPLES as f64 / reg.sample_rate;
    let start_bucket = (reg.mod_offset_sec / bucket_sec).floor().max(0.0) as usize;
    let max_buckets = (reg.duration_sec / bucket_sec).ceil().max(0.0) as usize;
    let end_bucket = (start_bucket + max_buckets).min(reg.peaks.len());

    let step = ((1.0 / (bucket_sec as f32 * editor.px_per_second)).ceil() as usize).max(1);
    let mut b = start_bucket;
    while b < end_bucket {
        let t = reg.start_sec + (b - start_bucket) as f64 * bucket_sec;
        let x = canvas_rect.min.x + ((t - editor.scroll_seconds) as f32) * editor.px_per_second;
        if x >= canvas_rect.min.x && x <= canvas_rect.max.x {
            let (lo, hi) = reg.peaks[b];
            painter.line_segment(
                [
                    Pos2::new(x, center_y - hi * amp_scale),
                    Pos2::new(x, center_y - lo * amp_scale),
                ],
                Stroke::new(1.0, Palette::WAVEFORM),
            );
        }
        b += step;
    }
}

fn blob_screen_rect(
    editor: &SoralusEditorUi,
    canvas_rect: Rect,
    reg: &RenderableRegion,
    blob: &NoteBlob,
) -> Rect {
    let sr = reg.sample_rate.max(1.0);
    let start_sec = reg.start_sec
        + (blob.start_sample as i64 + blob.time_offset_samples) as f64 / sr
        - reg.mod_offset_sec;
    let dur_sec = (blob.duration_samples as f64 / sr).max(0.02);
    let x0 =
        canvas_rect.min.x + ((start_sec - editor.scroll_seconds) as f32) * editor.px_per_second;
    let x1 = (x0 + (dur_sec as f32) * editor.px_per_second).max(x0 + 8.0);
    let cy = midi_to_y(editor, canvas_rect, blob.effective_midi());
    let half_h = (editor.px_per_semitone * 0.44 * blob.rms_level.clamp(0.45, 1.0)).max(5.0);
    Rect::from_min_max(Pos2::new(x0, cy - half_h), Pos2::new(x1, cy + half_h))
}

fn draw_note_blob(
    editor: &SoralusEditorUi,
    painter: &egui::Painter,
    canvas_rect: Rect,
    reg: &RenderableRegion,
    blob: &NoteBlob,
    rect: Rect,
    is_selected: bool,
) {
    let edited = blob.is_edited();

    // Ghost outline at original detected pitch/position when edited
    if edited {
        let sr = reg.sample_rate.max(1.0);
        let orig_sec = reg.start_sec + blob.start_sample as f64 / sr - reg.mod_offset_sec;
        let orig_x0 =
            canvas_rect.min.x + ((orig_sec - editor.scroll_seconds) as f32) * editor.px_per_second;
        let orig_y = midi_to_y(editor, canvas_rect, blob.detected_midi);
        let ghost_rect = Rect::from_min_size(
            Pos2::new(orig_x0, orig_y - rect.height() * 0.45),
            Vec2::new(rect.width(), rect.height() * 0.9),
        );
        painter.rect_stroke(
            ghost_rect,
            CornerRadius::same(7),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(180, 190, 210, 70)),
            egui::StrokeKind::Inside,
        );
    }

    let base_color = if blob.muted {
        Color32::from_rgb(95, 102, 118)
    } else if edited {
        Palette::ACCENT_CYAN
    } else if blob.kind == BlobKind::Polyphonic {
        Palette::ACCENT_PURPLE
    } else if blob.kind == BlobKind::Percussive {
        Palette::ACCENT_GREEN
    } else {
        Palette::ACCENT_ORANGE
    };

    let alpha = if blob.muted {
        if is_selected { 125 } else { 80 }
    } else if is_selected {
        225
    } else {
        175
    };
    let fill =
        Color32::from_rgba_unmultiplied(base_color.r(), base_color.g(), base_color.b(), alpha);
    let border = if is_selected {
        Stroke::new(2.0, Color32::WHITE)
    } else if blob.muted {
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(180, 185, 200, 90))
    } else {
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 90))
    };

    painter.rect(
        rect,
        CornerRadius::same(8),
        fill,
        border,
        egui::StrokeKind::Inside,
    );

    // Draw frame-by-frame pitch contour trace inside pitched blobs
    if blob.kind != BlobKind::Percussive && blob.pitch_contour.len() >= 2 {
        let shift = blob.pitch_offset_semitones + blob.fine_cents / 100.0;
        let n = blob.pitch_contour.len();
        let points: Vec<Pos2> = blob
            .pitch_contour
            .iter()
            .enumerate()
            .map(|(i, &p)| {
                let frac = i as f32 / (n - 1).max(1) as f32;
                let x = rect.min.x + frac * rect.width();
                let y = midi_to_y(editor, canvas_rect, p + shift)
                    .clamp(rect.min.y + 2.0, rect.max.y - 2.0);
                Pos2::new(x, y)
            })
            .collect();
        painter.add(egui::Shape::line(
            points,
            Stroke::new(1.4, Color32::from_rgb(20, 24, 32)),
        ));
    }

    // Label when blob is wide enough (include [M] for muted or F±x for formant shifts)
    if rect.width() > 38.0 {
        let mut label = if blob.kind == BlobKind::Percussive {
            "Vox".to_string()
        } else {
            midi_to_note_name(blob.effective_midi())
        };
        if blob.muted {
            label.push_str(" [M]");
        } else if blob.formant_shift_semitones.abs() >= 0.1 {
            let _ = write!(label, " F{:+.0}", blob.formant_shift_semitones);
        }
        painter.text(
            Pos2::new(rect.min.x + 6.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::monospace(10.0),
            if blob.muted {
                Color32::from_rgb(220, 224, 232)
            } else {
                Color32::from_rgb(16, 18, 24)
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_blob_interaction(
    editor: &mut SoralusEditorUi,
    ui: &egui::Ui,
    shared: &SoralusSharedState,
    response: &egui::Response,
    hit_blob: Option<(AudioModificationId, NoteBlob, f64)>,
    regions: &[RenderableRegion],
    pitch_center: f32,
    global_formant: f32,
) {
    if response.double_clicked()
        && let Some((mod_id, mut blob, _)) = hit_blob.clone()
    {
        blob.snap_to_nearest_semitone();
        shared.upsert_blob_edit(mod_id, blob.to_edit());
        shared.audition_blob(mod_id, blob.id, pitch_center, global_formant);
        return;
    }

    if response.drag_started() {
        if let Some((mod_id, blob, _)) = hit_blob {
            editor.selected = Some((mod_id, blob.id));
            if let Some(pos) = response.interact_pointer_pos() {
                editor.drag_origin = Some(DragOrigin {
                    mod_id,
                    blob_id: blob.id,
                    start_pitch_offset: blob.pitch_offset_semitones,
                    start_fine_cents: blob.fine_cents,
                    start_formant_shift: blob.formant_shift_semitones,
                    start_time_offset: blob.time_offset_samples,
                    start_gain_db: blob.gain_db,
                    start_muted: blob.muted,
                    start_pointer: pos,
                });
            }
            shared.audition_blob(mod_id, blob.id, pitch_center, global_formant);
        } else {
            editor.selected = None;
            editor.drag_origin = None;
        }
    } else if response.clicked() {
        if let Some((mod_id, blob, _)) = hit_blob {
            editor.selected = Some((mod_id, blob.id));
            shared.audition_blob(mod_id, blob.id, pitch_center, global_formant);
        } else {
            editor.selected = None;
        }
    }

    if response.dragged()
        && let (Some(origin), Some(cur_pos)) = (editor.drag_origin, response.interact_pointer_pos())
    {
        let delta = cur_pos - origin.start_pointer;
        let fine_mod = ui.input(|i| i.modifiers.alt || i.modifiers.shift);
        let sr = regions
            .iter()
            .find(|r| r.mod_id == origin.mod_id)
            .map_or(48_000.0, |r| r.sample_rate);

        let mut pitch_offset = origin.start_pitch_offset;
        let mut fine_cents = origin.start_fine_cents;
        let mut formant_shift = origin.start_formant_shift;
        let mut time_offset = origin.start_time_offset;
        let mut gain_db = origin.start_gain_db;

        match editor.tool {
            EditTool::Pitch => {
                let delta_st = -delta.y / editor.px_per_semitone;
                if editor.snap_semitone && !fine_mod {
                    pitch_offset = (origin.start_pitch_offset + delta_st)
                        .round()
                        .clamp(-24.0, 24.0);
                } else {
                    let raw = (origin.start_pitch_offset + delta_st).clamp(-24.0, 24.0);
                    pitch_offset = raw.trunc();
                    fine_cents = ((raw - pitch_offset) * 100.0).clamp(-100.0, 100.0);
                }
            }
            EditTool::Timing => {
                let delta_sec = f64::from(delta.x) / f64::from(editor.px_per_second);
                time_offset = origin.start_time_offset + (delta_sec * sr).round() as i64;
            }
            EditTool::Gain => {
                gain_db = (origin.start_gain_db - delta.y * 0.12).clamp(-24.0, 12.0);
            }
            EditTool::Formant => {
                let delta_fmt = -delta.y / (editor.px_per_semitone * 0.8);
                formant_shift = (origin.start_formant_shift + delta_fmt).clamp(-12.0, 12.0);
            }
        }

        shared.upsert_blob_edit(
            origin.mod_id,
            NoteBlobEdit {
                blob_id: origin.blob_id,
                pitch_offset_semitones: pitch_offset,
                fine_cents,
                formant_shift_semitones: formant_shift,
                time_offset_samples: time_offset,
                gain_db,
                muted: origin.start_muted,
            },
        );
    }

    if response.drag_stopped()
        && let Some(origin) = editor.drag_origin.take()
    {
        shared.audition_blob(origin.mod_id, origin.blob_id, pitch_center, global_formant);
    }
}

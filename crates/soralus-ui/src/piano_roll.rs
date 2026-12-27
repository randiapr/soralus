use crate::ruler::KEYBOARD_W;
use crate::{DragOrigin, Palette, SoralusEditorUi};
use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use soralus_core::{
    AudioModificationId, AudioSourceData, EditTool, NoteBlob, NoteBlobEdit, SoralusSharedState,
    TempoMap, midi_to_note_name,
};
use std::sync::Arc;

#[derive(Clone)]
struct RenderableRegion {
    mod_id: AudioModificationId,
    start_sec: f64,
    duration_sec: f64,
    mod_offset_sec: f64,
    sample_rate: f64,
    peaks: Arc<Vec<(f32, f32)>>,
    blobs: Vec<NoteBlob>,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn draw_piano_roll(
    editor: &mut SoralusEditorUi,
    ui: &mut egui::Ui,
    shared: &SoralusSharedState,
    pitch_center: f32,
) {
    let available = ui.available_size().max(Vec2::new(200.0, 160.0));
    let (rect, response) = ui.allocate_exact_size(available, Sense::click_and_drag());

    let keyboard_rect = Rect::from_min_size(rect.min, Vec2::new(KEYBOARD_W, rect.height()));
    let canvas_rect = Rect::from_min_max(Pos2::new(rect.min.x + KEYBOARD_W, rect.min.y), rect.max);

    // Wheel zoom & vertical/horizontal pan
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta);
        let ctrl_or_cmd = ui.input(|i| i.modifiers.command || i.modifiers.ctrl);
        if ctrl_or_cmd && scroll.y.abs() > 0.1 {
            let factor = (1.0 + scroll.y * 0.004).clamp(0.75, 1.35);
            editor.px_per_second = (editor.px_per_second * factor).clamp(40.0, 900.0);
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
    let (tempo_map, regions, has_any_audio) = shared.read_document(|doc| {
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
                blobs: doc.effective_blobs_for_modification(m.id),
            });
        }
        (doc.tempo_map.clone(), out, !doc.sources.is_empty())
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
    draw_beat_grid(editor, &canvas_painter, canvas_rect, &tempo_map);

    if !has_any_audio {
        canvas_painter.text(
            canvas_rect.center(),
            Align2::CENTER_CENTER,
            "Waiting for ARA 2 host timeline/audio or click \"Open Audio...\" / \"Demo\" above",
            FontId::proportional(14.0),
            Palette::TEXT_MUTED,
        );
    }

    // Draw background waveforms & interactive note blobs
    let mut hit_blob: Option<(AudioModificationId, NoteBlob, f64)> = None;
    let pointer_pos = response.interact_pointer_pos();

    for reg in &regions {
        draw_region_waveform(editor, &canvas_painter, canvas_rect, reg);

        for blob in &reg.blobs {
            let blob_rect = blob_screen_rect(editor, canvas_rect, reg, blob);
            if blob_rect.max.x < canvas_rect.min.x || blob_rect.min.x > canvas_rect.max.x {
                continue;
            }
            if let Some(p) = pointer_pos
                && blob_rect.expand(4.0).contains(p)
            {
                hit_blob = Some((reg.mod_id, blob.clone(), reg.sample_rate));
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

    // Handle pointer interactions (select, double-click snap, drag pitch/timing/gain)
    handle_blob_interaction(
        editor,
        ui,
        shared,
        &response,
        hit_blob,
        &regions,
        pitch_center,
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

    // Request continuous repaint while playing so the playhead glides smoothly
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

        // Horizontal lane on canvas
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

        // Piano key in left gutter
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

    let base_color = if edited {
        Palette::ACCENT_CYAN
    } else {
        Palette::ACCENT_ORANGE
    };
    let fill = Color32::from_rgba_unmultiplied(
        base_color.r(),
        base_color.g(),
        base_color.b(),
        if is_selected { 225 } else { 175 },
    );
    let border = if is_selected {
        Stroke::new(2.0, Color32::WHITE)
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

    // Draw frame-by-frame pitch contour trace inside the blob
    if blob.pitch_contour.len() >= 2 {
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

    // Label when blob is wide enough
    if rect.width() > 38.0 {
        painter.text(
            Pos2::new(rect.min.x + 6.0, rect.center().y),
            Align2::LEFT_CENTER,
            midi_to_note_name(blob.effective_midi()),
            FontId::monospace(10.0),
            Color32::from_rgb(16, 18, 24),
        );
    }
}

fn handle_blob_interaction(
    editor: &mut SoralusEditorUi,
    ui: &egui::Ui,
    shared: &SoralusSharedState,
    response: &egui::Response,
    hit_blob: Option<(AudioModificationId, NoteBlob, f64)>,
    regions: &[RenderableRegion],
    pitch_center: f32,
) {
    if response.double_clicked()
        && let Some((mod_id, mut blob, _)) = hit_blob.clone()
    {
        blob.snap_to_nearest_semitone();
        shared.upsert_blob_edit(
            mod_id,
            NoteBlobEdit {
                blob_id: blob.id,
                pitch_offset_semitones: blob.pitch_offset_semitones,
                fine_cents: blob.fine_cents,
                time_offset_samples: blob.time_offset_samples,
                gain_db: blob.gain_db,
            },
        );
        shared.audition_blob(mod_id, blob.id, pitch_center);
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
                    start_time_offset: blob.time_offset_samples,
                    start_gain_db: blob.gain_db,
                    start_pointer: pos,
                });
            }
            shared.audition_blob(mod_id, blob.id, pitch_center);
        } else {
            editor.selected = None;
            editor.drag_origin = None;
        }
    } else if response.clicked() {
        if let Some((mod_id, blob, _)) = hit_blob {
            editor.selected = Some((mod_id, blob.id));
            shared.audition_blob(mod_id, blob.id, pitch_center);
        } else {
            editor.selected = None;
        }
    }

    if response.dragged()
        && let (Some(origin), Some(cur_pos)) = (editor.drag_origin, response.interact_pointer_pos())
    {
        let delta = cur_pos - origin.start_pointer;
        let alt_held = ui.input(|i| i.modifiers.alt);
        let sr = regions
            .iter()
            .find(|r| r.mod_id == origin.mod_id)
            .map_or(48_000.0, |r| r.sample_rate);

        let mut pitch_offset = origin.start_pitch_offset;
        let mut fine_cents = origin.start_fine_cents;
        let mut time_offset = origin.start_time_offset;
        let mut gain_db = origin.start_gain_db;

        match editor.tool {
            EditTool::Pitch => {
                let delta_st = -delta.y / editor.px_per_semitone;
                if editor.snap_semitone && !alt_held {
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
        }

        shared.upsert_blob_edit(
            origin.mod_id,
            NoteBlobEdit {
                blob_id: origin.blob_id,
                pitch_offset_semitones: pitch_offset,
                fine_cents,
                time_offset_samples: time_offset,
                gain_db,
            },
        );
    }

    if response.drag_stopped()
        && let Some(origin) = editor.drag_origin.take()
    {
        shared.audition_blob(origin.mod_id, origin.blob_id, pitch_center);
    }
}

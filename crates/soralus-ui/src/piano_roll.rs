use crate::ruler::{KEYBOARD_W, TIMEFRAME_BAR_H, choose_time_step, format_timecode};
use crate::{
    DragOrigin, Palette, PlayheadScrubState, SeparationDragState, SoralusEditorUi, TimeframeMode,
};
use egui::{Align2, Color32, CornerRadius, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use soralus_core::{
    AlgorithmMode, AudioCommand, AudioModificationId, AudioSourceData, BlobKind, EditTool,
    NoteBlob, NoteBlobEdit, NoteBlobId, NoteSeparation, SeparationKind, SibilanceSpan,
    SoralusSharedState, TempoMap, midi_to_note_name,
};
use std::collections::BTreeMap;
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
    separations: Vec<NoteSeparation>,
}

#[derive(Clone, Copy, Debug)]
struct HitSeparation {
    mod_id: AudioModificationId,
    separation: NoteSeparation,
    sample_rate: f64,
    boundary_sample: usize,
    screen_x: f32,
}

#[allow(clippy::too_many_lines)]
pub(crate) fn draw_piano_roll(
    editor: &mut SoralusEditorUi,
    ui: &mut egui::Ui,
    shared: &Arc<SoralusSharedState>,
    pitch_center: f32,
    global_formant: f32,
) {
    let raw_avail = ui.available_size();
    let available = Vec2::new(
        raw_avail.x.max(200.0),
        (raw_avail.y - TIMEFRAME_BAR_H).max(96.0),
    );
    let (rect, _) = ui.allocate_exact_size(available, Sense::hover());

    let keyboard_rect = Rect::from_min_size(rect.min, Vec2::new(KEYBOARD_W, rect.height()));
    let canvas_rect = Rect::from_min_max(Pos2::new(rect.min.x + KEYBOARD_W, rect.min.y), rect.max);
    let keyboard_resp = ui.interact(
        keyboard_rect,
        ui.scope_id().with("soralus_piano_keyboard"),
        Sense::click_and_drag(),
    );
    let response = ui.interact(
        canvas_rect,
        ui.scope_id().with("soralus_piano_canvas"),
        Sense::click_and_drag(),
    );
    editor.last_canvas_width = canvas_rect.width().max(120.0);
    editor.last_canvas_height = canvas_rect.height().max(96.0);

    // Audition piano reference tone when clicking or glissando-dragging across the piano keyboard.
    let y_to_midi = |y: f32| -> i32 {
        (editor.top_midi - (y - keyboard_rect.min.y) / editor.px_per_semitone.max(1.0))
            .round()
            .clamp(0.0, 127.0) as i32
    };
    if keyboard_resp.is_pointer_button_down_on() || keyboard_resp.dragged() {
        if let Some(pos) = keyboard_resp.interact_pointer_pos() {
            let midi = y_to_midi(pos.y);
            if editor.pressed_piano_key != Some(midi) {
                editor.pressed_piano_key = Some(midi);
                shared.audition_piano_key(midi as u8);
                ui.ctx().request_repaint();
            }
        }
    } else if keyboard_resp.clicked() && editor.pressed_piano_key.is_none() {
        if let Some(pos) = keyboard_resp.interact_pointer_pos() {
            let midi = y_to_midi(pos.y);
            shared.audition_piano_key(midi as u8);
            ui.ctx().request_repaint();
        }
    } else if editor.pressed_piano_key.is_some()
        && (keyboard_resp.drag_stopped() || !ui.input(|i| i.pointer.primary_down()))
    {
        editor.pressed_piano_key = None;
        shared.stop_piano_key();
        ui.ctx().request_repaint();
    }

    // Universal DAW cursor-anchored zoom & pan:
    // - Trackpad pinch -> cursor-anchored horizontal time zoom
    // - Cmd/Ctrl/Alt + Shift + Scroll -> cursor-anchored vertical pitch zoom
    // - Cmd/Ctrl/Alt + Scroll -> cursor-anchored horizontal time zoom
    // - Shift + Scroll -> horizontal pan
    // - Plain scroll -> vertical pitch pan & horizontal timeline pan
    if response.hovered() || keyboard_resp.hovered() {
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
    let (tempo_map, doc_dur, regions) = shared.read_document(|doc| {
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
                separations: src.separations.clone(),
            });
        }
        (doc.tempo_map.clone(), doc.total_duration_seconds(), out)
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
    let mut hit_blob: Option<(AudioModificationId, NoteBlob, f64, f32, Rect)> = None;
    let mut hit_sep: Option<(HitSeparation, f32)> = None;
    let pointer_pos = response
        .interact_pointer_pos()
        .or_else(|| ui.input(|i| i.pointer.hover_pos()));

    for reg in &regions {
        draw_sibilance_regions(editor, &canvas_painter, canvas_rect, reg);
        draw_region_waveform(editor, &canvas_painter, canvas_rect, reg);

        let mut blob_rects: BTreeMap<NoteBlobId, (&NoteBlob, Rect)> = BTreeMap::new();
        for blob in &reg.blobs {
            let blob_rect = blob_screen_rect(editor, canvas_rect, reg, blob);
            blob_rects.insert(blob.id, (blob, blob_rect));
            if blob_rect.max.x < canvas_rect.min.x || blob_rect.min.x > canvas_rect.max.x {
                continue;
            }
            if let Some(p) = pointer_pos
                && blob_rect.expand(4.0).contains(p)
            {
                let dist_y = (p.y - blob_rect.center().y).abs();
                let better = hit_blob.as_ref().is_none_or(|prev| dist_y < prev.3);
                if better {
                    hit_blob = Some((reg.mod_id, blob.clone(), reg.sample_rate, dist_y, blob_rect));
                }
            }
            let is_selected = editor.is_selected(reg.mod_id, blob.id);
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

        // Draw soft/hard separation indicators & hit-test boundaries.
        draw_and_hittest_separations(
            editor,
            &canvas_painter,
            canvas_rect,
            reg,
            &blob_rects,
            pointer_pos,
            &mut hit_sep,
        );
    }

    let hit_sep_clean = hit_sep.map(|(h, _)| h);

    // Visual cursor & split preview guide when hovering with separation or timing tools.
    if response.hovered()
        && let Some(p) = pointer_pos
        && canvas_rect.contains(p)
    {
        match editor.tool {
            EditTool::NoteSeparation => {
                if hit_sep_clean.is_some() || editor.sep_drag.is_some() {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                } else if let Some((mod_id, ref blob, _, _, blob_rect)) = hit_blob {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                    // Draw vertical cut hairline across hovered blob (and any overlapping selected blobs).
                    let cut_x = p.x.clamp(blob_rect.min.x + 3.0, blob_rect.max.x - 3.0);
                    let mut y_min = blob_rect.min.y - 3.0;
                    let mut y_max = blob_rect.max.y + 3.0;
                    if editor.is_selected(mod_id, blob.id)
                        && let Some(reg) = regions.iter().find(|r| r.mod_id == mod_id)
                    {
                        for other in &reg.blobs {
                            if editor.is_selected(mod_id, other.id) {
                                let r = blob_screen_rect(editor, canvas_rect, reg, other);
                                if cut_x >= r.min.x + 2.0 && cut_x <= r.max.x - 2.0 {
                                    y_min = y_min.min(r.min.y - 3.0);
                                    y_max = y_max.max(r.max.y + 3.0);
                                }
                            }
                        }
                    }
                    canvas_painter.line_segment(
                        [Pos2::new(cut_x, y_min), Pos2::new(cut_x, y_max)],
                        Stroke::new(1.3, Palette::ACCENT_CYAN),
                    );
                }
            }
            EditTool::SeparationType => {
                if let Some(hs) = hit_sep_clean {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    let tip = match (hs.separation.kind, hs.separation.can_be_soft) {
                        (SeparationKind::Soft, _) => "Soft (double-click → Hard)",
                        (SeparationKind::Hard, true) => "Hard (double-click → Soft)",
                        (SeparationKind::Hard, false) => "Hard (locked)",
                    };
                    let tip_rect = Rect::from_min_size(
                        Pos2::new(
                            (hs.screen_x + 8.0).min(canvas_rect.max.x - 160.0),
                            (p.y - 24.0).max(canvas_rect.min.y + 4.0),
                        ),
                        Vec2::new(152.0, 18.0),
                    );
                    canvas_painter.rect_filled(
                        tip_rect,
                        CornerRadius::same(4),
                        Color32::from_rgba_unmultiplied(16, 20, 30, 225),
                    );
                    canvas_painter.text(
                        tip_rect.center(),
                        Align2::CENTER_CENTER,
                        tip,
                        FontId::monospace(9.5),
                        Color32::from_rgb(220, 232, 248),
                    );
                }
            }
            EditTool::Timing => {
                if let Some((_, _, _, _, blob_rect)) = hit_blob
                    && (p.x - blob_rect.max.x).abs() <= 5.0
                {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                }
            }
            _ => {}
        }
    }

    if response.secondary_clicked() {
        editor.context_blob = hit_blob.as_ref().map(|(m, b, _, _, _)| (*m, b.id));
        if let Some(sel) = editor.context_blob
            && !editor.is_selected(sel.0, sel.1)
        {
            editor.select_single(sel);
        }
    }

    // Right-click DAW context menu (Note Editor + Note Separation Tool commands)
    let active_algo = shared.current_algorithm_mode();
    let sel_count = editor.selection_count();
    let single_target = if sel_count == 1 {
        editor.selected.or(editor.context_blob)
    } else if sel_count == 0 {
        editor.context_blob
    } else {
        None
    };
    let single_has_follower = single_target.is_some_and(|(mod_id, blob_id)| {
        shared.read_document(|doc| {
            let Some(src_id) = doc.modifications.get(&mod_id).map(|m| m.source_id) else {
                return false;
            };
            doc.sources.get(&src_id).is_some_and(|src| {
                soralus_core::separation::find_following_blob_id(src, blob_id).is_some()
            })
        })
    });

    response.context_menu(|ui| {
        let is_sep_tool = matches!(
            editor.tool,
            EditTool::NoteSeparation | EditTool::SeparationType
        );
        let has_target = sel_count > 0 || editor.context_blob.is_some();

        if is_sep_tool {
            let sep_key = editor.shortcuts.binding_display(
                crate::preferences::ShortcutAction::SeparateNote,
            );
            let trill_key = editor.shortcuts.binding_display(
                crate::preferences::ShortcutAction::SeparateNotesAsTrills,
            );
            let merge_key = editor.shortcuts.binding_display(
                crate::preferences::ShortcutAction::MergeNotes,
            );
            let sep_label = if sep_key == "Unassigned" {
                "Separate Note".to_owned()
            } else {
                format!("Separate Note ({sep_key})")
            };
            let trill_label = if trill_key == "Unassigned" {
                "Separate Notes as Trills".to_owned()
            } else {
                format!("Separate Notes as Trills ({trill_key})")
            };
            let merge_label = if merge_key == "Unassigned" {
                "Merge Notes".to_owned()
            } else {
                format!("Merge Notes ({merge_key})")
            };

            if ui
                .add_enabled(has_target, egui::Button::new(sep_label))
                .clicked()
            {
                editor.execute_separate_note(shared, editor.context_blob);
                ui.close();
            }
            // "Separate Notes as Trills" is ONLY available in Melodic algorithm mode (grayed out otherwise).
            let trills_enabled = has_target && active_algo == AlgorithmMode::Melodic;
            if ui
                .add_enabled(trills_enabled, egui::Button::new(trill_label))
                .on_disabled_hover_text(
                    "Separate Notes as Trills is only available when the Melodic (Lead) algorithm is active",
                )
                .clicked()
            {
                editor.execute_separate_notes_as_trills(shared, editor.context_blob);
                ui.close();
            }
            // "Merge Notes" merges a single note with the one that follows; grayed out if >1 note is selected.
            let merge_enabled = sel_count <= 1 && single_has_follower;
            if ui
                .add_enabled(merge_enabled, egui::Button::new(merge_label))
                .on_disabled_hover_text(if sel_count > 1 {
                    "Select a single note to merge with the note that follows"
                } else {
                    "No following note available to merge"
                })
                .clicked()
            {
                editor.execute_merge_notes(shared, editor.context_blob);
                ui.close();
            }
            ui.separator();
        }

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
            if !is_sep_tool {
                ui.menu_button("Note Separation", |ui| {
                    if ui
                        .add_enabled(has_target, egui::Button::new("Separate Note"))
                        .clicked()
                    {
                        editor.execute_separate_note(shared, editor.context_blob);
                        ui.close();
                    }
                    let trills_enabled = has_target && active_algo == AlgorithmMode::Melodic;
                    if ui
                        .add_enabled(trills_enabled, egui::Button::new("Separate Notes as Trills"))
                        .clicked()
                    {
                        editor.execute_separate_notes_as_trills(shared, editor.context_blob);
                        ui.close();
                    }
                    let merge_enabled = sel_count <= 1 && single_has_follower;
                    if ui
                        .add_enabled(merge_enabled, egui::Button::new("Merge Notes"))
                        .clicked()
                    {
                        editor.execute_merge_notes(shared, editor.context_blob);
                        ui.close();
                    }
                });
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
            ui.separator();
            let sep_k = editor.shortcuts.binding_display(
                crate::preferences::ShortcutAction::ToolNoteSeparation,
            );
            let typ_k = editor.shortcuts.binding_display(
                crate::preferences::ShortcutAction::ToolSeparationType,
            );
            if ui.button(format!("{sep_k}  Note Separation")).clicked() {
                editor.tool = EditTool::NoteSeparation;
                ui.close();
            }
            if ui.button(format!("{typ_k}  Separation Type")).clicked() {
                editor.tool = EditTool::SeparationType;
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
                    editor.spawn_algorithm_change(Arc::clone(shared), mode);
                    ui.close();
                }
            }
        });
        ui.separator();
        if ui.button("Preferences → Shortcuts…").clicked() {
            editor.about_modal.close();
            editor.preferences_modal = crate::preferences::PreferencesModalState::Open {
                capturing: None,
            };
            ui.close();
        }
    });

    // Handle pointer interactions (playhead line drag + separation tool + marquee + blob edits)
    let hit_clean = hit_blob.map(|(m, b, sr, _, r)| (m, b, sr, r));
    handle_blob_interaction(
        editor,
        ui,
        shared,
        &response,
        canvas_rect,
        doc_dur,
        hit_clean,
        hit_sep_clean,
        &regions,
        pitch_center,
        global_formant,
    );

    // Draw active marquee box selection rectangle on top of blobs.
    if let (Some(origin), Some(cur)) = (editor.marquee_origin, response.interact_pointer_pos()) {
        let mrect = Rect::from_two_pos(origin, cur).intersect(canvas_rect);
        canvas_painter.rect(
            mrect,
            CornerRadius::same(2),
            Color32::from_rgba_unmultiplied(34, 178, 194, 34),
            Stroke::new(1.1, Palette::ACCENT_CYAN),
            egui::StrokeKind::Inside,
        );
    }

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
            Stroke::new(1.8, Palette::PLAYHEAD),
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
                if midi.rem_euclid(12) == 0 { 1.1 } else { 0.7 },
                if midi.rem_euclid(12) == 0 {
                    Palette::GRID_BAR
                } else {
                    Palette::GRID_BEAT
                },
            ),
        );

        let key_rect = Rect::from_min_max(
            Pos2::new(keyboard_rect.min.x, y_top),
            Pos2::new(keyboard_rect.max.x, y_bot),
        );
        let is_pressed = editor.pressed_piano_key == Some(midi);
        let key_fill = if is_pressed {
            Palette::ACCENT_CYAN
        } else if black {
            Color32::from_rgb(42, 47, 58)
        } else {
            Color32::from_rgb(252, 253, 255)
        };
        painter.rect_filled(key_rect, 0.0, key_fill);
        painter.line_segment(
            [key_rect.left_bottom(), key_rect.right_bottom()],
            Stroke::new(0.7, Color32::from_rgb(186, 193, 206)),
        );

        if is_pressed || midi.rem_euclid(12) == 0 {
            let label = midi_to_note_name(midi as f32);
            painter.text(
                Pos2::new(key_rect.max.x - 6.0, key_rect.center().y),
                Align2::RIGHT_CENTER,
                label,
                FontId::monospace(10.0),
                if is_pressed {
                    Color32::from_rgb(12, 16, 22)
                } else {
                    Color32::from_rgb(38, 44, 56)
                },
            );
        }
    }

    painter.line_segment(
        [keyboard_rect.right_top(), keyboard_rect.right_bottom()],
        Stroke::new(1.1, Color32::from_rgb(142, 152, 170)),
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
                Color32::from_rgb(56, 104, 178),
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
    let start_sec =
        reg.start_sec + blob.effective_logical_start_sample() as f64 / sr - reg.mod_offset_sec;
    let end_sec =
        reg.start_sec + blob.effective_logical_end_sample() as f64 / sr - reg.mod_offset_sec;
    let dur_sec = (end_sec - start_sec).max(0.015);
    let x0 =
        canvas_rect.min.x + ((start_sec - editor.scroll_seconds) as f32) * editor.px_per_second;
    let x1 = (x0 + (dur_sec as f32) * editor.px_per_second).max(x0 + 8.0);
    let cy = midi_to_y(editor, canvas_rect, blob.effective_midi());
    let max_half_h = (editor.px_per_semitone * 0.44).max(3.0);
    let half_h =
        (editor.px_per_semitone * 0.42 * blob.rms_level.clamp(0.45, 1.0)).clamp(3.0, max_half_h);
    Rect::from_min_max(Pos2::new(x0, cy - half_h), Pos2::new(x1, cy + half_h))
}

/// Draw soft (thin vertical line + pitch glide link) and hard (bracket) note separations
/// and hit-test the pointer against separation boundaries.
#[allow(clippy::too_many_lines)]
fn draw_and_hittest_separations(
    editor: &SoralusEditorUi,
    painter: &egui::Painter,
    canvas_rect: Rect,
    reg: &RenderableRegion,
    blob_rects: &BTreeMap<NoteBlobId, (&NoteBlob, Rect)>,
    pointer_pos: Option<Pos2>,
    hit_sep: &mut Option<(HitSeparation, f32)>,
) {
    let sep_tool_active = matches!(
        editor.tool,
        EditTool::NoteSeparation | EditTool::SeparationType
    );

    for &sep in &reg.separations {
        let (Some(&(left, left_rect)), Some(&(right, right_rect))) = (
            blob_rects.get(&sep.left_blob_id),
            blob_rects.get(&sep.right_blob_id),
        ) else {
            continue;
        };

        let sep_x = f32::midpoint(left_rect.max.x, right_rect.min.x);
        if sep_x < canvas_rect.min.x - 10.0 || sep_x > canvas_rect.max.x + 10.0 {
            continue;
        }
        let y_top = left_rect.min.y.min(right_rect.min.y) - 3.0;
        let y_bot = left_rect.max.y.max(right_rect.max.y) + 3.0;

        let mut hovered = false;
        if let Some(p) = pointer_pos {
            let dx = (p.x - sep_x).abs();
            if dx <= 6.5 && p.y >= y_top - 4.0 && p.y <= y_bot + 4.0 {
                hovered = true;
                let better = hit_sep.as_ref().is_none_or(|prev| dx < prev.1);
                if better {
                    let boundary_sample =
                        usize::midpoint(left.logical_end_sample(), right.logical_start_sample());
                    *hit_sep = Some((
                        HitSeparation {
                            mod_id: reg.mod_id,
                            separation: sep,
                            sample_rate: reg.sample_rate,
                            boundary_sample,
                            screen_x: sep_x,
                        },
                        dx,
                    ));
                }
            }
        }

        let is_dragged = editor.sep_drag.as_ref().is_some_and(|d| {
            d.mod_id == reg.mod_id
                && d.targets
                    .iter()
                    .any(|&(l, r, _)| l == sep.left_blob_id && r == sep.right_blob_id)
        });

        match sep.kind {
            SeparationKind::Soft => {
                // Soft separation: thin vertical line between notes + continuous pitch-curve bridge.
                if left.kind != BlobKind::Percussive && right.kind != BlobKind::Percussive {
                    let left_shift = left.pitch_offset_semitones + left.fine_cents / 100.0;
                    let right_shift = right.pitch_offset_semitones + right.fine_cents / 100.0;
                    let left_end_midi = left
                        .pitch_contour
                        .last()
                        .copied()
                        .unwrap_or(left.detected_midi)
                        + left_shift;
                    let right_start_midi = right
                        .pitch_contour
                        .first()
                        .copied()
                        .unwrap_or(right.detected_midi)
                        + right_shift;
                    let y0 = midi_to_y(editor, canvas_rect, left_end_midi)
                        .clamp(left_rect.min.y + 1.0, left_rect.max.y - 1.0);
                    let y1 = midi_to_y(editor, canvas_rect, right_start_midi)
                        .clamp(right_rect.min.y + 1.0, right_rect.max.y - 1.0);
                    painter.line_segment(
                        [
                            Pos2::new(left_rect.max.x, y0),
                            Pos2::new(right_rect.min.x, y1),
                        ],
                        Stroke::new(1.5, Color32::from_rgb(28, 36, 52)),
                    );
                }

                let line_color = if is_dragged || (hovered && sep_tool_active) {
                    Palette::ACCENT_CYAN
                } else if sep_tool_active {
                    Color32::from_rgb(26, 32, 46)
                } else {
                    Color32::from_rgba_unmultiplied(28, 34, 48, 165)
                };
                let width = if is_dragged || (hovered && sep_tool_active) {
                    2.2
                } else {
                    1.2
                };
                painter.line_segment(
                    [Pos2::new(sep_x, y_top), Pos2::new(sep_x, y_bot)],
                    Stroke::new(width, line_color),
                );
            }
            SeparationKind::Hard => {
                // Hard separation: bracket glyphs (']' on left note end, '[' on right note start).
                let bracket_color = if is_dragged || (hovered && sep_tool_active) {
                    Palette::ACCENT_ORANGE
                } else if sep_tool_active {
                    Color32::from_rgb(20, 26, 38)
                } else {
                    Color32::from_rgba_unmultiplied(24, 30, 44, 195)
                };
                let stroke = Stroke::new(
                    if is_dragged || (hovered && sep_tool_active) {
                        2.1
                    } else {
                        1.5
                    },
                    bracket_color,
                );
                let tick = 4.5_f32;
                let lx = (left_rect.max.x - 0.5).min(sep_x - 1.0);
                let rx = (right_rect.min.x + 0.5).max(sep_x + 1.0);
                // Left closing bracket ']'
                let ly0 = left_rect.min.y - 1.5;
                let ly1 = left_rect.max.y + 1.5;
                painter.add(egui::Shape::line(
                    vec![
                        Pos2::new(lx - tick, ly0),
                        Pos2::new(lx, ly0),
                        Pos2::new(lx, ly1),
                        Pos2::new(lx - tick, ly1),
                    ],
                    stroke,
                ));
                // Right opening bracket '['
                let ry0 = right_rect.min.y - 1.5;
                let ry1 = right_rect.max.y + 1.5;
                painter.add(egui::Shape::line(
                    vec![
                        Pos2::new(rx + tick, ry0),
                        Pos2::new(rx, ry0),
                        Pos2::new(rx, ry1),
                        Pos2::new(rx + tick, ry1),
                    ],
                    stroke,
                ));
            }
        }
    }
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
            Stroke::new(1.1, Color32::from_rgba_unmultiplied(76, 88, 110, 135)),
            egui::StrokeKind::Inside,
        );
    }

    let base_color = if blob.muted {
        Color32::from_rgb(168, 176, 190)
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
        if is_selected { 195 } else { 150 }
    } else if is_selected {
        250
    } else {
        228
    };
    let fill =
        Color32::from_rgba_unmultiplied(base_color.r(), base_color.g(), base_color.b(), alpha);
    let border = if is_selected {
        Stroke::new(2.2, Color32::from_rgb(18, 22, 32))
    } else if blob.muted {
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(92, 102, 118, 160))
    } else {
        Stroke::new(1.1, Color32::from_rgba_unmultiplied(28, 34, 46, 145))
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
            Stroke::new(1.6, Color32::from_rgb(16, 20, 28)),
        ));
    }

    // Label when blob is wide enough (clipped inside the capsule so text never spills outside)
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
        let label_painter = painter.with_clip_rect(rect.shrink2(Vec2::new(3.0, 0.0)));
        label_painter.text(
            Pos2::new(rect.min.x + 6.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::monospace(10.0),
            if blob.muted {
                Color32::from_rgb(48, 54, 66)
            } else {
                Color32::from_rgb(14, 18, 26)
            },
        );
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn handle_blob_interaction(
    editor: &mut SoralusEditorUi,
    ui: &mut egui::Ui,
    shared: &SoralusSharedState,
    response: &egui::Response,
    canvas_rect: Rect,
    doc_dur: f64,
    hit_blob: Option<(AudioModificationId, NoteBlob, f64, Rect)>,
    hit_sep: Option<HitSeparation>,
    regions: &[RenderableRegion],
    pitch_center: f32,
    global_formant: f32,
) {
    let sr = shared.sample_rate().max(1.0);
    let max_samples = (doc_dur * sr).round().max(0.0) as i64;
    let x_to_sample = |x: f32| -> i64 {
        let sec = (editor.scroll_seconds
            + f64::from(x - canvas_rect.min.x) / f64::from(editor.px_per_second.max(1.0)))
        .max(0.0);
        let raw = (sec * sr).round() as i64;
        if max_samples > 0 {
            raw.clamp(0, max_samples)
        } else {
            raw.max(0)
        }
    };

    if editor.playhead_scrub.is_scrubbing() {
        if response.dragged() {
            if let Some(pos) = response.interact_pointer_pos() {
                shared.seek_playhead(x_to_sample(pos.x));
            }
            ui.ctx().request_repaint();
            return;
        }
        if response.drag_stopped() {
            let final_sample = response
                .interact_pointer_pos()
                .map_or_else(|| shared.playhead_samples(), |pos| x_to_sample(pos.x));
            shared.seek_playhead(final_sample);
            if let PlayheadScrubState::Scrubbing {
                resume_on_release: true,
            } = editor.playhead_scrub
                && (max_samples == 0 || final_sample < max_samples)
            {
                shared.send_audio_command(AudioCommand::StandalonePlay);
            }
            editor.playhead_scrub = PlayheadScrubState::Idle;
            ui.ctx().request_repaint();
            return;
        }
    }

    // Active horizontal drag of one or more note separations (Note Separation Tool).
    if let Some(sep_drag) = editor.sep_drag.clone() {
        if response.dragged() {
            if let Some(cur_pos) = response.interact_pointer_pos() {
                let dx = cur_pos.x - sep_drag.start_pointer_x;
                let delta_sec = f64::from(dx) / f64::from(editor.px_per_second.max(1.0));
                let delta_samples = (delta_sec * sep_drag.sample_rate).round() as i64;
                let moves: Vec<(NoteBlobId, NoteBlobId, usize)> = sep_drag
                    .targets
                    .iter()
                    .map(|&(l, r, init_s)| (l, r, (init_s as i64 + delta_samples).max(0) as usize))
                    .collect();
                shared.move_separations(sep_drag.mod_id, &moves);
                ui.ctx().request_repaint();
            }
            return;
        }
        if response.drag_stopped() {
            editor.sep_drag = None;
            ui.ctx().request_repaint();
            return;
        }
    }

    // Active marquee box-selection drag on empty canvas.
    if let Some(origin) = editor.marquee_origin {
        if response.dragged() {
            if let Some(cur) = response.interact_pointer_pos() {
                let mrect = Rect::from_two_pos(origin, cur).intersect(canvas_rect);
                let mut picked = Vec::new();
                for reg in regions {
                    for b in &reg.blobs {
                        let br = blob_screen_rect(editor, canvas_rect, reg, b);
                        if mrect.intersects(br) {
                            picked.push((reg.mod_id, b.id));
                        }
                    }
                }
                editor.select_many(picked);
            }
            ui.ctx().request_repaint();
            return;
        }
        if response.drag_stopped() {
            editor.marquee_origin = None;
            ui.ctx().request_repaint();
            return;
        }
    }

    // Double-click interactions depend on active tool.
    if response.double_clicked() {
        match editor.tool {
            EditTool::NoteSeparation => {
                // 1) Double-click on an existing separation -> remove it (and separations of other selected notes).
                if let Some(hs) = hit_sep {
                    let mut pairs = vec![(hs.separation.left_blob_id, hs.separation.right_blob_id)];
                    let sel_ids = editor.selected_ids_for_mod(hs.mod_id);
                    if sel_ids.len() > 1
                        && let Some(reg) = regions.iter().find(|r| r.mod_id == hs.mod_id)
                    {
                        for s in &reg.separations {
                            let touches_sel = sel_ids.contains(&s.left_blob_id)
                                || sel_ids.contains(&s.right_blob_id);
                            let pair = (s.left_blob_id, s.right_blob_id);
                            if touches_sel && !pairs.contains(&pair) {
                                pairs.push(pair);
                            }
                        }
                    }
                    let removed = shared.remove_separations(hs.mod_id, &pairs);
                    if removed > 0 {
                        editor.select_single((hs.mod_id, hs.separation.left_blob_id));
                        editor.set_banner(format!("Removed {removed} note separation(s)"));
                    }
                    return;
                }
                // 2) Double-click inside a note -> insert a note separation (and across all overlapping selected notes).
                if let (Some((mod_id, blob, reg_sr, _)), Some(pos)) =
                    (hit_blob.clone(), response.interact_pointer_pos())
                    && let Some(reg) = regions.iter().find(|r| r.mod_id == mod_id)
                {
                    let click_sec = editor.scroll_seconds
                        + f64::from(pos.x - canvas_rect.min.x)
                            / f64::from(editor.px_per_second.max(1.0));
                    let source_sec = (click_sec - reg.start_sec + reg.mod_offset_sec).max(0.0);
                    let click_sample = (source_sec * reg_sr).round() as i64;
                    let split_sample = (click_sample - blob.time_offset_samples).max(0) as usize;

                    let sel_ids = editor.selected_ids_for_mod(mod_id);
                    let target_ids: Vec<NoteBlobId> =
                        if sel_ids.len() > 1 && sel_ids.contains(&blob.id) {
                            // Split all overlapping selected notes that span this timestamp.
                            reg.blobs
                                .iter()
                                .filter(|b| {
                                    sel_ids.contains(&b.id)
                                        && split_sample > b.logical_start_sample()
                                        && split_sample < b.logical_end_sample()
                                })
                                .map(|b| b.id)
                                .collect()
                        } else {
                            vec![blob.id]
                        };

                    let pairs = shared.split_notes_at_sample(mod_id, &target_ids, split_sample);
                    if !pairs.is_empty() {
                        let mut next_sel = Vec::with_capacity(pairs.len() * 2);
                        for (l, r) in &pairs {
                            next_sel.push((mod_id, *l));
                            next_sel.push((mod_id, *r));
                        }
                        editor.select_many(next_sel);
                        editor.set_banner(format!("Inserted {} note separation(s)", pairs.len()));
                        if let Some((l, _)) = pairs.first() {
                            shared.audition_blob(mod_id, *l, pitch_center, global_formant);
                        }
                    }
                    return;
                }
            }
            EditTool::SeparationType => {
                // Double-click on a separation -> toggle between Hard and Soft.
                if let Some(hs) = hit_sep {
                    let mut pairs = vec![(hs.separation.left_blob_id, hs.separation.right_blob_id)];
                    let sel_ids = editor.selected_ids_for_mod(hs.mod_id);
                    if sel_ids.len() > 1
                        && let Some(reg) = regions.iter().find(|r| r.mod_id == hs.mod_id)
                    {
                        for s in &reg.separations {
                            let touches_sel = sel_ids.contains(&s.left_blob_id)
                                || sel_ids.contains(&s.right_blob_id);
                            let pair = (s.left_blob_id, s.right_blob_id);
                            if touches_sel && !pairs.contains(&pair) {
                                pairs.push(pair);
                            }
                        }
                    }
                    match shared.toggle_separations_kind(hs.mod_id, &pairs) {
                        Ok(toggled) => {
                            let kind_str = match toggled[0].2 {
                                SeparationKind::Soft => "Soft",
                                SeparationKind::Hard => "Hard",
                            };
                            editor.set_banner(format!(
                                "Switched {} separation(s) to {kind_str}",
                                toggled.len()
                            ));
                        }
                        Err(msg) => {
                            editor.set_banner(msg.to_owned());
                        }
                    }
                    return;
                }
            }
            _ => {
                if let Some((mod_id, mut blob, _, _)) = hit_blob.clone() {
                    blob.snap_to_nearest_semitone();
                    shared.upsert_blob_edit(mod_id, blob.to_edit());
                    shared.audition_blob(mod_id, blob.id, pitch_center, global_formant);
                    return;
                }
            }
        }
    }

    let add_select_mod = ui.input(|i| i.modifiers.shift || i.modifiers.command || i.modifiers.ctrl);

    if response.drag_started() {
        // Note Separation Tool: dragging a separation moves it horizontally (and synced separations of other selected notes).
        if editor.tool == EditTool::NoteSeparation
            && let Some(hs) = hit_sep
            && let Some(pos) = response.interact_pointer_pos()
        {
            let mut targets = vec![(
                hs.separation.left_blob_id,
                hs.separation.right_blob_id,
                hs.boundary_sample,
            )];
            let sel_ids = editor.selected_ids_for_mod(hs.mod_id);
            if sel_ids.len() > 1
                && let Some(reg) = regions.iter().find(|r| r.mod_id == hs.mod_id)
            {
                for s in &reg.separations {
                    if (s.left_blob_id == hs.separation.left_blob_id
                        && s.right_blob_id == hs.separation.right_blob_id)
                        || !(sel_ids.contains(&s.left_blob_id)
                            || sel_ids.contains(&s.right_blob_id))
                    {
                        continue;
                    }
                    if let (Some(lb), Some(rb)) = (
                        reg.blobs.iter().find(|b| b.id == s.left_blob_id),
                        reg.blobs.iter().find(|b| b.id == s.right_blob_id),
                    ) {
                        let boundary =
                            usize::midpoint(lb.logical_end_sample(), rb.logical_start_sample());
                        targets.push((s.left_blob_id, s.right_blob_id, boundary));
                    }
                }
            }
            editor.sep_drag = Some(SeparationDragState {
                mod_id: hs.mod_id,
                sample_rate: hs.sample_rate,
                start_pointer_x: pos.x,
                targets,
            });
            return;
        }

        if let Some((mod_id, blob, _, blob_rect)) = hit_blob {
            if !editor.is_selected(mod_id, blob.id) {
                editor.select_single((mod_id, blob.id));
            }
            if !matches!(
                editor.tool,
                EditTool::NoteSeparation | EditTool::SeparationType
            ) {
                if let Some(pos) = response.interact_pointer_pos() {
                    let resize_right_edge =
                        editor.tool == EditTool::Timing && (pos.x - blob_rect.max.x).abs() <= 5.0;
                    editor.drag_origin = Some(DragOrigin {
                        mod_id,
                        blob_id: blob.id,
                        detected_midi: blob.detected_midi,
                        start_pitch_offset: blob.pitch_offset_semitones,
                        start_fine_cents: blob.fine_cents,
                        start_formant_shift: blob.formant_shift_semitones,
                        start_time_offset: blob.time_offset_samples,
                        start_end_offset: blob.end_offset_samples,
                        start_gain_db: blob.gain_db,
                        start_muted: blob.muted,
                        resize_right_edge,
                        start_pointer: pos,
                    });
                }
                shared.audition_blob(mod_id, blob.id, pitch_center, global_formant);
            }
        } else if let Some(pos) = response.interact_pointer_pos() {
            let playhead_sec = shared.playhead_samples() as f64 / sr;
            let playhead_x = canvas_rect.min.x
                + ((playhead_sec - editor.scroll_seconds) as f32) * editor.px_per_second;
            if pos.x >= canvas_rect.min.x && (pos.x - playhead_x).abs() <= 8.0 {
                let resume_on_release = shared.is_standalone_playing();
                if resume_on_release {
                    shared.send_audio_command(AudioCommand::StandaloneStop);
                }
                editor.playhead_scrub = PlayheadScrubState::Scrubbing { resume_on_release };
                shared.seek_playhead(x_to_sample(pos.x));
                ui.ctx().request_repaint();
                return;
            }
            editor.clear_selection();
            editor.drag_origin = None;
            editor.marquee_origin = Some(pos);
        } else {
            editor.clear_selection();
            editor.drag_origin = None;
        }
    } else if response.clicked() {
        if let Some((mod_id, blob, _, _)) = hit_blob {
            if add_select_mod {
                editor.toggle_select((mod_id, blob.id));
            } else {
                editor.select_single((mod_id, blob.id));
            }
            shared.audition_blob(mod_id, blob.id, pitch_center, global_formant);
        } else if hit_sep.is_none() {
            editor.clear_selection();
        }
    }

    if response.dragged()
        && let (Some(origin), Some(cur_pos)) = (editor.drag_origin, response.interact_pointer_pos())
    {
        let delta = cur_pos - origin.start_pointer;
        let fine_mod = ui.input(|i| i.modifiers.alt || i.modifiers.shift);
        let reg_sr = regions
            .iter()
            .find(|r| r.mod_id == origin.mod_id)
            .map_or(48_000.0, |r| r.sample_rate);

        if origin.resize_right_edge {
            let delta_sec = f64::from(delta.x) / f64::from(editor.px_per_second);
            let next_end_offset = origin.start_end_offset + (delta_sec * reg_sr).round() as i64;
            shared.adjust_note_end_timing(origin.mod_id, origin.blob_id, next_end_offset);
            return;
        }

        let mut pitch_offset = origin.start_pitch_offset;
        let mut fine_cents = origin.start_fine_cents;
        let mut formant_shift = origin.start_formant_shift;
        let mut time_offset = origin.start_time_offset;
        let mut end_offset = origin.start_end_offset;
        let mut gain_db = origin.start_gain_db;

        match editor.tool {
            EditTool::Pitch => {
                let delta_st = -delta.y / editor.px_per_semitone;
                let (next_offset, next_cents) = compute_pitch_drag(
                    origin.detected_midi,
                    origin.start_pitch_offset,
                    origin.start_fine_cents,
                    delta_st,
                    editor.snap_semitone && !fine_mod,
                );
                pitch_offset = next_offset;
                fine_cents = next_cents;
            }
            EditTool::Timing => {
                let delta_sec = f64::from(delta.x) / f64::from(editor.px_per_second);
                let delta_samples = (delta_sec * reg_sr).round() as i64;
                time_offset = origin.start_time_offset + delta_samples;
                end_offset = origin.start_end_offset + delta_samples;
            }
            EditTool::Gain => {
                gain_db = (origin.start_gain_db - delta.y * 0.12).clamp(-24.0, 12.0);
            }
            EditTool::Formant => {
                let delta_fmt = -delta.y / (editor.px_per_semitone * 0.8);
                formant_shift = (origin.start_formant_shift + delta_fmt).clamp(-12.0, 12.0);
            }
            EditTool::NoteSeparation | EditTool::SeparationType => {}
        }

        shared.upsert_blob_edit(
            origin.mod_id,
            NoteBlobEdit {
                blob_id: origin.blob_id,
                pitch_offset_semitones: pitch_offset,
                fine_cents,
                formant_shift_semitones: formant_shift,
                time_offset_samples: time_offset,
                end_offset_samples: end_offset,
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

/// Compute `(pitch_offset_semitones, fine_cents)` for a vertical pitch drag.
///
/// When `snap_semitone` is enabled, snaps the resulting **absolute MIDI pitch**
/// (`detected_midi + pitch_offset + fine_cents/100`) to an exact integer semitone
/// with `0` cents so the note bar sits centered inside its piano-roll lane rather
/// than crossing the horizontal semitone boundary line.
#[must_use]
pub(crate) fn compute_pitch_drag(
    detected_midi: f32,
    start_pitch_offset: f32,
    start_fine_cents: f32,
    delta_st: f32,
    snap_semitone: bool,
) -> (f32, f32) {
    let start_total = start_pitch_offset + start_fine_cents / 100.0;
    if snap_semitone {
        let target_midi = (detected_midi + start_total + delta_st).round();
        let offset = (target_midi - detected_midi).clamp(-24.0, 24.0);
        (offset, 0.0)
    } else {
        let raw = (start_total + delta_st).clamp(-24.0, 24.0);
        let offset = raw.trunc();
        let cents = ((raw - offset) * 100.0).clamp(-100.0, 100.0);
        (offset, cents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_pitch_drag_centers_off_pitch_note_inside_semitone_lane() {
        // Example from real vocal take: G4 -37c (MIDI 66.63) sits near the F#4/G4 line (66.50).
        let detected = 66.63_f32;

        // Dragging slightly with Snap enabled snaps straight to exact G4 (67.0, 0c).
        let (off0, cents0) = compute_pitch_drag(detected, 0.0, 0.0, 0.1, true);
        assert!((cents0).abs() < 1e-6);
        assert!(((detected + off0) - 67.0).abs() < 1e-4);

        // Dragging up ~1 semitone snaps to exact G#4 (68.0, 0c), never G#4 -37c (67.63).
        let (off1, cents1) = compute_pitch_drag(detected, 0.0, 0.0, 1.0, true);
        assert!((cents1).abs() < 1e-6);
        assert!(((detected + off1) - 68.0).abs() < 1e-4);

        // Verify snapped blob rect stays strictly inside its lane boundaries at all vertical zooms.
        let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        let reg = RenderableRegion {
            mod_id: 1,
            start_sec: 0.0,
            duration_sec: 2.0,
            mod_offset_sec: 0.0,
            sample_rate: 48_000.0,
            peaks: Arc::new(Vec::new()),
            sibilance_regions: Vec::new(),
            blobs: Vec::new(),
            separations: Vec::new(),
        };
        let blob = NoteBlob {
            id: 1,
            source_id: 1,
            start_sample: 0,
            duration_samples: 24_000,
            detected_midi: detected,
            pitch_offset_semitones: off0,
            fine_cents: cents0,
            formant_shift_semitones: 0.0,
            time_offset_samples: 0,
            end_offset_samples: 0,
            gain_db: 0.0,
            muted: false,
            rms_level: 1.0,
            sibilance_ratio: 0.0,
            kind: BlobKind::Melodic,
            pitch_contour: Vec::new(),
            harmonic_track: None,
        };
        for ppst in [10.0_f32, 16.0, 22.0, 40.0, 56.0] {
            let mut editor = SoralusEditorUi::new();
            editor.px_per_semitone = ppst;
            editor.top_midi = 75.0;
            let rect = blob_screen_rect(&editor, canvas, &reg, &blob);
            let lane_top = midi_to_y(&editor, canvas, 67.5);
            let lane_bot = midi_to_y(&editor, canvas, 66.5);
            assert!(
                rect.min.y > lane_top && rect.max.y < lane_bot,
                "snapped blob crossed lane border at ppst={ppst}: rect=({}..{}) vs lane=({lane_top}..{lane_bot})",
                rect.min.y,
                rect.max.y
            );
        }
    }
}

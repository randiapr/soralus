use crate::{Palette, SoralusEditorUi};
use egui::{Align, Color32, FontId, Layout, RichText, Vec2};
use soralus_core::{AraStatusSnapshot, SoralusSharedState, midi_to_note_name};

const INSPECTOR_COL_GAP: f32 = 8.0;
const MAX_DOC_NAME_CHARS: usize = 14;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct InspectorLayoutMetrics {
    pub left_content_right: f32,
    pub left_col_right: f32,
    pub right_col_left: f32,
    pub right_col_right: f32,
    pub panel_inner_right: f32,
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn draw_inspector_bar(
    editor: &mut SoralusEditorUi,
    ui: &mut egui::Ui,
    shared: &SoralusSharedState,
    ara: &AraStatusSnapshot,
    pitch_center: f32,
    global_formant: f32,
) -> InspectorLayoutMetrics {
    let (src_count, reg_count, blob_count, algo) = shared.read_document(|doc| {
        let blobs: usize = doc.sources.values().map(|s| s.detected_blobs.len()).sum();
        let algo = doc
            .sources
            .values()
            .next()
            .map_or(soralus_core::AlgorithmMode::Melodic, |s| s.algorithm);
        (doc.sources.len(), doc.regions.len(), blobs, algo)
    });

    let inner_rect = ui.max_rect();
    let total_w = inner_rect.width().max(0.0);
    let compact = total_w < 1040.0;

    let doc_label = if ara.connected {
        truncate_label(
            &ara.document_name,
            if compact { 8 } else { MAX_DOC_NAME_CHARS },
        )
    } else {
        "Local".to_owned()
    };
    let diag_text = if compact {
        format!("{doc_label} · {blob_count}n · {}", algo.short_label())
    } else {
        format!(
            "{doc_label} | {src_count} src · {reg_count} rgn · {blob_count} notes · {}",
            algo.short_label()
        )
    };

    let diag_font = FontId::proportional(10.5);
    let diag_galley =
        ui.painter()
            .layout_no_wrap(diag_text.clone(), diag_font, Palette::TEXT_MUTED);
    let right_w = (diag_galley.size().x + 6.0).min(total_w * 0.36);
    let left_w = (total_w - right_w - INSPECTOR_COL_GAP).max(0.0);

    let left_rect =
        egui::Rect::from_min_size(inner_rect.min, Vec2::new(left_w, inner_rect.height()));
    let right_rect = egui::Rect::from_min_max(
        egui::pos2(inner_rect.right() - right_w, inner_rect.top()),
        inner_rect.max,
    );

    let left_resp = ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(left_rect)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.set_clip_rect(left_rect.intersect(ui.clip_rect()));
            ui.spacing_mut().item_spacing = Vec2::new(if compact { 4.0 } else { 6.0 }, 4.0);
            if compact {
                ui.spacing_mut().button_padding = Vec2::new(4.0, 2.0);
            }

            let sel_count = editor.selection_count();
            if sel_count > 1 {
                ui.label(
                    RichText::new(format!("{sel_count} notes"))
                        .color(Palette::ACCENT_CYAN)
                        .strong(),
                );
                ui.separator();
                let targets: Vec<_> = editor.selected_blobs.iter().copied().collect();
                if ui
                    .button(if compact { "Snp" } else { "Snap All" })
                    .on_hover_text("Snap all selected notes to nearest semitone (S)")
                    .clicked()
                {
                    for &(mod_id, blob_id) in &targets {
                        if let Some(mut b) = shared.read_document(|doc| {
                            doc.effective_blobs_for_modification(mod_id)
                                .into_iter()
                                .find(|b| b.id == blob_id)
                        }) {
                            b.snap_to_nearest_semitone();
                            shared.upsert_blob_edit(mod_id, b.to_edit());
                        }
                    }
                }
                if ui
                    .button(if compact { "Sep" } else { "Separate" })
                    .on_hover_text("Separate selected notes automatically")
                    .clicked()
                {
                    editor.execute_separate_note(shared, None);
                }
                if ui
                    .button(if compact { "Rst" } else { "Reset All" })
                    .on_hover_text("Reset edits on selected notes (Del)")
                    .clicked()
                {
                    for &(mod_id, blob_id) in &targets {
                        if let Some(mut b) = shared.read_document(|doc| {
                            doc.effective_blobs_for_modification(mod_id)
                                .into_iter()
                                .find(|b| b.id == blob_id)
                        }) {
                            b.reset_edits();
                            shared.upsert_blob_edit(mod_id, b.to_edit());
                        }
                    }
                }
            } else if let Some((mod_id, blob_id)) = editor.selected {
                let selected_info = shared.read_document(|doc| {
                    let m = doc.modifications.get(&mod_id)?;
                    let sr = doc.sources.get(&m.source_id)?.sample_rate.max(1.0);
                    let blob = doc
                        .effective_blobs_for_modification(mod_id)
                        .into_iter()
                        .find(|b| b.id == blob_id)?;
                    Some((blob, sr))
                });

                if let Some((mut blob, sr)) = selected_info {
                    ui.label(
                        RichText::new(midi_to_note_name(blob.effective_midi()))
                            .color(Palette::ACCENT_CYAN)
                            .strong(),
                    );
                    ui.separator();

                    let mut changed = false;
                    ui.label(
                        RichText::new(if compact { "P" } else { "Pitch" })
                            .color(Palette::TEXT_MUTED),
                    );
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut blob.pitch_offset_semitones)
                                .range(-24.0..=24.0)
                                .speed(0.1)
                                .suffix("st"),
                        )
                        .on_hover_text("Note pitch offset (semitones)")
                        .changed();

                    ui.label(
                        RichText::new(if compact { "¢" } else { "Fine" })
                            .color(Palette::TEXT_MUTED),
                    );
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut blob.fine_cents)
                                .range(-100.0..=100.0)
                                .speed(1.0)
                                .suffix("¢"),
                        )
                        .on_hover_text("Fine pitch offset (cents)")
                        .changed();

                    ui.label(
                        RichText::new(if compact { "F" } else { "Fmt" }).color(Palette::TEXT_MUTED),
                    );
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut blob.formant_shift_semitones)
                                .range(-12.0..=12.0)
                                .speed(0.1)
                                .suffix("st"),
                        )
                        .on_hover_text("Per-note formant shift (semitones)")
                        .changed();

                    let mut offset_ms = blob.time_offset_samples as f64 * 1000.0 / sr;
                    ui.label(
                        RichText::new(if compact { "T" } else { "Time" })
                            .color(Palette::TEXT_MUTED),
                    );
                    if ui
                        .add(
                            egui::DragValue::new(&mut offset_ms)
                                .range(-2000.0..=2000.0)
                                .speed(1.0)
                                .suffix("ms"),
                        )
                        .on_hover_text("Timing offset (milliseconds)")
                        .changed()
                    {
                        blob.time_offset_samples = (offset_ms * sr / 1000.0).round() as i64;
                        changed = true;
                    }

                    ui.label(
                        RichText::new(if compact { "G" } else { "Gain" })
                            .color(Palette::TEXT_MUTED),
                    );
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut blob.gain_db)
                                .range(-24.0..=12.0)
                                .speed(0.2)
                                .suffix("dB"),
                        )
                        .on_hover_text("Note gain trim (dB)")
                        .changed();

                    let mute_resp = ui
                        .selectable_label(
                            blob.muted,
                            RichText::new(if compact { "M" } else { "Mute" }).color(
                                if blob.muted {
                                    Palette::PLAYHEAD
                                } else {
                                    Color32::from_rgb(215, 220, 232)
                                },
                            ),
                        )
                        .on_hover_text(
                            "Mute this vocal note (M) — isolates individual singers in Vocal DNA mode",
                        );
                    if mute_resp.clicked() {
                        blob.muted = !blob.muted;
                        changed = true;
                    }

                    if ui
                        .button(if compact { "Snp" } else { "Snap" })
                        .on_hover_text("Snap note to nearest semitone (S)")
                        .clicked()
                    {
                        blob.snap_to_nearest_semitone();
                        changed = true;
                    }
                    if ui
                        .button(if compact { "Rst" } else { "Reset" })
                        .on_hover_text("Reset selected note edits (Del)")
                        .clicked()
                    {
                        blob.reset_edits();
                        changed = true;
                    }

                    if changed {
                        shared.upsert_blob_edit(mod_id, blob.to_edit());
                        if !blob.muted {
                            shared.audition_blob(mod_id, blob.id, pitch_center, global_formant);
                        }
                    }
                }
            } else if let Some(progress) = shared.loading_progress() {
                let pct = (progress.fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
                ui.label(
                    RichText::new(format!("{} ({pct}%)", progress.label))
                        .color(Palette::ACCENT_CYAN),
                );
            } else {
                let banner_text = editor.status_banner.lock().ok().and_then(|g| g.clone());
                if let Some(msg) = banner_text {
                    ui.label(RichText::new(msg).color(Color32::from_rgb(200, 210, 225)));
                } else {
                    let tip = if compact {
                        "Click blob • Drag edit • F6 Separate • Right-click menu"
                    } else {
                        "Click/Shift-click select • Drag edit • F6 Separate (F6×2 Type) • Right-click menu"
                    };
                    ui.label(RichText::new(tip).color(Palette::TEXT_MUTED));
                }
            }

            ui.min_rect().right()
        },
    );

    let right_resp = ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(right_rect)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
            ui.label(
                RichText::new(diag_text)
                    .size(10.5)
                    .color(Palette::TEXT_MUTED),
            );
        },
    );

    InspectorLayoutMetrics {
        left_content_right: left_resp.inner,
        left_col_right: left_rect.right(),
        right_col_left: right_resp.response.rect.left(),
        right_col_right: right_resp.response.rect.right(),
        panel_inner_right: inner_rect.right(),
    }
}

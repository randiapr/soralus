use crate::{Palette, PlayheadScrubState, SoralusEditorUi, TimeframeMode};
use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use soralus_core::{AudioCommand, SoralusSharedState};

/// Width of the left piano-keyboard gutter (shared with `piano_roll.rs`).
pub(crate) const KEYBOARD_W: f32 = 58.0;
/// Height of the dual Bars + Timeframe ruler at the top of the piano roll.
const RULER_H: f32 = 38.0;
/// Height of the interactive bottom Timeframe Overview / Scrollbar strip.
pub(crate) const TIMEFRAME_BAR_H: f32 = 22.0;
const ZOOM_STRIP_W: f32 = 88.0;

/// Format seconds as a compact studio timeframe string (`M:SS.t` or `M:SS.cc`).
#[must_use]
pub(crate) fn format_timecode(seconds: f64, hundredths: bool) -> String {
    let clamped = seconds.max(0.0);
    let mins = (clamped / 60.0).floor() as u64;
    let rem = clamped - (mins as f64) * 60.0;
    if hundredths {
        format!("{mins}:{rem:05.2}")
    } else {
        format!("{mins}:{rem:04.1}")
    }
}

/// Choose adaptive `(major_step_sec, minor_step_sec)` so timeframe labels stay crisp and
/// never collide at any horizontal zoom level (`30..=1400 px/s`).
#[must_use]
pub(crate) fn choose_time_step(px_per_second: f32) -> (f64, f64) {
    const CANDIDATES: [(f64, f64); 10] = [
        (0.1, 0.05),
        (0.25, 0.05),
        (0.5, 0.1),
        (1.0, 0.25),
        (2.0, 0.5),
        (5.0, 1.0),
        (10.0, 2.0),
        (15.0, 5.0),
        (30.0, 5.0),
        (60.0, 15.0),
    ];
    let pps = px_per_second.max(1.0);
    for &(major, minor) in &CANDIDATES {
        if major as f32 * pps >= 64.0 {
            return (major, minor);
        }
    }
    (60.0, 15.0)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn draw_tempo_ruler(
    editor: &mut SoralusEditorUi,
    ui: &mut egui::Ui,
    shared: &SoralusSharedState,
) {
    let available = ui.available_width().max(200.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(available, RULER_H), Sense::hover());
    let painter = ui.painter_at(rect);

    // Background & bottom border
    painter.rect_filled(rect, 0.0, Palette::BG_PANEL);
    painter.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0, Palette::BORDER),
    );

    let (bpm, (num, den), tempo_map, doc_dur) = shared.read_document(|doc| {
        let bpm = doc.tempo_map.bpm_at_seconds(0.0);
        let sig = doc.tempo_map.time_signature_at_beat(0.0);
        (
            bpm,
            sig,
            doc.tempo_map.clone(),
            doc.total_duration_seconds(),
        )
    });

    let corner_rect = Rect::from_min_size(rect.min, Vec2::new(KEYBOARD_W, RULER_H));
    let zoom_rect = Rect::from_min_max(
        Pos2::new(
            (rect.max.x - ZOOM_STRIP_W).max(corner_rect.max.x),
            rect.min.y,
        ),
        rect.max,
    );
    let timeline_rect = Rect::from_min_max(
        Pos2::new(rect.min.x + KEYBOARD_W, rect.min.y),
        Pos2::new(zoom_rect.min.x, rect.max.y),
    );

    // Click / drag on timeline ruler seeks & scrubs playhead cleanly.
    let timeline_resp = ui.interact(
        timeline_rect,
        ui.scope_id().with("soralus_ruler_timeline"),
        Sense::click_and_drag(),
    );
    let sr = shared.sample_rate().max(1.0);
    let max_samples = (doc_dur * sr).round().max(0.0) as i64;
    let x_to_sample = |x: f32| -> i64 {
        let sec = (editor.scroll_seconds
            + f64::from(x - timeline_rect.min.x) / f64::from(editor.px_per_second.max(1.0)))
        .max(0.0);
        let raw = (sec * sr).round() as i64;
        if max_samples > 0 {
            raw.clamp(0, max_samples)
        } else {
            raw.max(0)
        }
    };

    if timeline_resp.drag_started() {
        let resume_on_release = shared.is_standalone_playing();
        if resume_on_release {
            shared.send_audio_command(AudioCommand::StandaloneStop);
        }
        editor.playhead_scrub = PlayheadScrubState::Scrubbing { resume_on_release };
        if let Some(pos) = timeline_resp.interact_pointer_pos() {
            shared.seek_playhead(x_to_sample(pos.x));
        }
        ui.ctx().request_repaint();
    } else if timeline_resp.dragged() {
        if let Some(pos) = timeline_resp.interact_pointer_pos() {
            shared.seek_playhead(x_to_sample(pos.x));
        }
        ui.ctx().request_repaint();
    } else if timeline_resp.drag_stopped() {
        let final_sample = timeline_resp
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
    } else if timeline_resp.clicked()
        && let Some(pos) = timeline_resp.interact_pointer_pos()
    {
        shared.seek_playhead(x_to_sample(pos.x));
        ui.ctx().request_repaint();
    }

    let playhead_sec = shared.playhead_samples() as f64 / sr;

    // Left corner badge: live playhead timecode + tempo; clicking cycles Bars+Time / Time / Bars.
    painter.rect_filled(corner_rect, 0.0, Color32::from_rgb(20, 22, 30));
    painter.line_segment(
        [corner_rect.right_top(), corner_rect.right_bottom()],
        Stroke::new(1.0, Palette::BORDER),
    );
    painter.text(
        Pos2::new(corner_rect.center().x, corner_rect.min.y + 11.0),
        Align2::CENTER_CENTER,
        format_timecode(playhead_sec, true),
        FontId::monospace(9.5),
        Palette::ACCENT_CYAN,
    );
    painter.text(
        Pos2::new(corner_rect.center().x, corner_rect.max.y - 10.0),
        Align2::CENTER_CENTER,
        format!("{bpm:.0} {num}/{den}"),
        FontId::monospace(8.5),
        Palette::TEXT_MUTED,
    );

    let corner_resp = ui.interact(
        corner_rect,
        ui.scope_id().with("soralus_timeframe_mode"),
        Sense::click(),
    );
    if corner_resp
        .on_hover_text(format!(
            "Ruler mode: {} (click to cycle Bars+Time / Time / Bars)",
            editor.timeframe_mode.label()
        ))
        .clicked()
    {
        editor.timeframe_mode = editor.timeframe_mode.next();
    }

    // Auto-scroll when Follow Playhead is enabled during DAW or local playback
    // (paused while the user is actively dragging/scrubbing the playhead marker).
    if editor.follow_playhead
        && !editor.playhead_scrub.is_scrubbing()
        && (shared.is_standalone_playing() || shared.is_daw_playing())
    {
        let visible_dur =
            f64::from(timeline_rect.width().max(1.0)) / f64::from(editor.px_per_second);
        if playhead_sec > editor.scroll_seconds + visible_dur * 0.85
            || playhead_sec < editor.scroll_seconds
        {
            editor.scroll_seconds = (playhead_sec - visible_dur * 0.15).max(0.0);
        }
    }

    // Bright timeline strip background so bar numbers, timecodes, and red playhead pop clearly.
    painter.rect_filled(timeline_rect, 0.0, Color32::from_rgb(232, 236, 243));
    painter.line_segment(
        [timeline_rect.left_bottom(), timeline_rect.right_bottom()],
        Stroke::new(1.0, Color32::from_rgb(164, 174, 190)),
    );

    let visible_start_sec = editor.scroll_seconds;
    let visible_end_sec =
        visible_start_sec + f64::from(timeline_rect.width()) / f64::from(editor.px_per_second);
    let mid_y = timeline_rect.center().y;

    let show_bars = matches!(
        editor.timeframe_mode,
        TimeframeMode::BarsAndTime | TimeframeMode::BarsOnly
    );
    let show_time = matches!(
        editor.timeframe_mode,
        TimeframeMode::BarsAndTime | TimeframeMode::TimeOnly
    );

    if show_bars && show_time {
        painter.line_segment(
            [
                Pos2::new(timeline_rect.min.x, mid_y),
                Pos2::new(timeline_rect.max.x, mid_y),
            ],
            Stroke::new(0.7, Color32::from_rgb(196, 204, 216)),
        );
    }

    // Top lane (or full ruler in BarsOnly): Musical bars & beats from TempoMap
    if show_bars {
        let lane_top = timeline_rect.min.y;
        let lane_bot = if show_time {
            mid_y
        } else {
            timeline_rect.max.y
        };
        let start_beat = tempo_map
            .seconds_to_beats(visible_start_sec)
            .floor()
            .max(0.0) as i64;
        let end_beat = tempo_map.seconds_to_beats(visible_end_sec).ceil().max(0.0) as i64;
        let beats_per_bar = i64::from(num.max(1));

        for beat in start_beat..=end_beat {
            let sec = tempo_map.beats_to_seconds(beat as f64);
            let x = timeline_rect.min.x + ((sec - visible_start_sec) as f32) * editor.px_per_second;
            if x < timeline_rect.min.x || x > timeline_rect.max.x {
                continue;
            }
            let is_bar = beat % beats_per_bar == 0;
            let tick_top = if is_bar {
                lane_top + 2.0
            } else {
                lane_bot - 6.0
            };
            painter.line_segment(
                [Pos2::new(x, tick_top), Pos2::new(x, lane_bot)],
                Stroke::new(
                    if is_bar { 1.1 } else { 0.8 },
                    if is_bar {
                        Color32::from_rgb(112, 124, 144)
                    } else {
                        Color32::from_rgb(172, 180, 194)
                    },
                ),
            );
            if is_bar {
                let bar_num = beat / beats_per_bar + 1;
                painter.text(
                    Pos2::new(x + 4.0, lane_top + 2.0),
                    Align2::LEFT_TOP,
                    format!("{bar_num}"),
                    FontId::monospace(9.5),
                    Color32::from_rgb(32, 38, 50),
                );
            }
        }
    }

    // Bottom lane (or full ruler in TimeOnly): Exact adaptive timeframe (M:SS.t) ticks
    if show_time {
        let lane_top = if show_bars {
            mid_y
        } else {
            timeline_rect.min.y
        };
        let lane_bot = timeline_rect.max.y;
        let (major_step, minor_step) = choose_time_step(editor.px_per_second);
        let first_minor = (visible_start_sec / minor_step).floor().max(0.0) as i64;
        let last_minor = (visible_end_sec / minor_step).ceil().max(0.0) as i64;
        let ratio = (major_step / minor_step).round().max(1.0) as i64;

        for idx in first_minor..=last_minor {
            let sec = idx as f64 * minor_step;
            let x = timeline_rect.min.x + ((sec - visible_start_sec) as f32) * editor.px_per_second;
            if x < timeline_rect.min.x || x > timeline_rect.max.x {
                continue;
            }
            let is_major = idx % ratio == 0;
            let tick_top = if is_major {
                lane_top + 2.0
            } else {
                lane_bot - 5.0
            };
            painter.line_segment(
                [Pos2::new(x, tick_top), Pos2::new(x, lane_bot)],
                Stroke::new(
                    if is_major { 1.0 } else { 0.7 },
                    if is_major {
                        Color32::from_rgb(112, 128, 152)
                    } else {
                        Color32::from_rgb(176, 184, 198)
                    },
                ),
            );
            if is_major {
                painter.text(
                    Pos2::new(x + 3.0, lane_top + 2.0),
                    Align2::LEFT_TOP,
                    format_timecode(sec, major_step < 0.2),
                    FontId::monospace(9.0),
                    Color32::from_rgb(42, 92, 136),
                );
            }
        }
    }

    // Playhead triangle on ruler
    let playhead_x =
        timeline_rect.min.x + ((playhead_sec - visible_start_sec) as f32) * editor.px_per_second;
    if playhead_x >= timeline_rect.min.x && playhead_x <= timeline_rect.max.x {
        let tip = Pos2::new(playhead_x, timeline_rect.max.y);
        let left = Pos2::new(playhead_x - 5.0, timeline_rect.max.y - 9.0);
        let right = Pos2::new(playhead_x + 5.0, timeline_rect.max.y - 9.0);
        painter.add(egui::Shape::convex_polygon(
            vec![tip, left, right],
            Palette::PLAYHEAD,
            Stroke::NONE,
        ));
    }

    // Compact DAW-friendly horizontal zoom strip (- / + / Fit) on the right corner of the ruler
    painter.rect_filled(zoom_rect, 0.0, Color32::from_rgb(20, 22, 30));
    painter.line_segment(
        [zoom_rect.left_top(), zoom_rect.left_bottom()],
        Stroke::new(1.0, Palette::BORDER),
    );
    let timeline_w = timeline_rect.width();
    let anchor_center = timeline_w * 0.5;
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(zoom_rect.shrink2(Vec2::new(3.0, 2.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(3.0, 0.0);
            ui.spacing_mut().button_padding = Vec2::new(5.0, 2.0);
            if ui
                .button("-")
                .on_hover_text("Zoom out timeline (- or Cmd/Ctrl/Alt + Scroll)")
                .clicked()
            {
                editor.zoom_horizontal_at(0.76, anchor_center);
            }
            if ui
                .button("+")
                .on_hover_text("Zoom in timeline (+ or Cmd/Ctrl/Alt + Scroll)")
                .clicked()
            {
                editor.zoom_horizontal_at(1.32, anchor_center);
            }
            if ui
                .button("Fit")
                .on_hover_text("Fit entire vocal timeframe & pitch range into view (F)")
                .clicked()
            {
                editor.fit_timeline_to_view(shared, timeline_w);
            }
        },
    );
}

/// Interactive bottom Timeframe Overview / Scrollbar strip + vertical pitch zoom (`V-` / `V+`).
#[allow(clippy::too_many_lines)]
pub(crate) fn draw_timeframe_overview(
    editor: &mut SoralusEditorUi,
    ui: &mut egui::Ui,
    shared: &SoralusSharedState,
) {
    let available = ui.available_width().max(200.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(available, TIMEFRAME_BAR_H), Sense::hover());
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, 0.0, Color32::from_rgb(19, 21, 28));
    painter.line_segment(
        [rect.left_top(), rect.right_top()],
        Stroke::new(1.0, Palette::BORDER),
    );

    // Left corner under piano keyboard: vertical pitch zoom controls (V- / V+)
    let vzoom_rect = Rect::from_min_size(rect.min, Vec2::new(KEYBOARD_W, TIMEFRAME_BAR_H));
    painter.rect_filled(vzoom_rect, 0.0, Color32::from_rgb(20, 22, 30));
    painter.line_segment(
        [vzoom_rect.right_top(), vzoom_rect.right_bottom()],
        Stroke::new(1.0, Palette::BORDER),
    );
    let anchor_y = editor.last_canvas_height * 0.5;
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(vzoom_rect.shrink2(Vec2::new(2.0, 1.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
            ui.spacing_mut().button_padding = Vec2::new(3.0, 0.0);
            if ui
                .button(RichText::new("V-").size(9.5))
                .on_hover_text("Zoom out pitch lanes vertically (Shift+- or Cmd/Ctrl+Shift+Scroll)")
                .clicked()
            {
                editor.zoom_vertical_at(0.82, anchor_y);
            }
            if ui
                .button(RichText::new("V+").size(9.5))
                .on_hover_text("Zoom in pitch lanes vertically (Shift++ or Cmd/Ctrl+Shift+Scroll)")
                .clicked()
            {
                editor.zoom_vertical_at(1.22, anchor_y);
            }
        },
    );

    // Right-hand visible timeframe range readout (e.g., "0:00.0–0:03.2 / 0:05.0")
    let readout_w = 136.0_f32.min((rect.width() - KEYBOARD_W) * 0.35).max(80.0);
    let readout_rect = Rect::from_min_max(Pos2::new(rect.max.x - readout_w, rect.min.y), rect.max);
    let track_rect = Rect::from_min_max(
        Pos2::new(vzoom_rect.max.x + 4.0, rect.min.y + 3.0),
        Pos2::new(
            (readout_rect.min.x - 4.0).max(vzoom_rect.max.x + 20.0),
            rect.max.y - 3.0,
        ),
    );

    let (doc_dur, mini_blobs) = shared.read_document(|doc| {
        let mut blobs = Vec::new();
        for region in doc.regions.values() {
            let Some(m) = doc.modifications.get(&region.modification_id) else {
                continue;
            };
            let Some(src) = doc.sources.get(&m.source_id) else {
                continue;
            };
            let sr = src.sample_rate.max(1.0);
            for b in doc.effective_blobs_for_modification(m.id) {
                let s = region.start_in_playback_seconds
                    + (b.start_sample as i64 + b.time_offset_samples) as f64 / sr
                    - region.start_in_modification_seconds;
                let d = b.duration_samples as f64 / sr;
                blobs.push((s.max(0.0), d.max(0.01), b.is_edited(), b.muted));
            }
        }
        (doc.total_duration_seconds(), blobs)
    });

    let visible_dur =
        f64::from(editor.last_canvas_width.max(120.0)) / f64::from(editor.px_per_second.max(1.0));
    let visible_end = editor.scroll_seconds + visible_dur;
    let total_dur = doc_dur.max(visible_end).max(4.0);

    // Draw bright overview track background & vivid miniature vocal blobs
    painter.rect_filled(
        track_rect,
        CornerRadius::same(3),
        Color32::from_rgb(234, 238, 245),
    );
    for &(start, dur, edited, muted) in &mini_blobs {
        let x0 = track_rect.min.x + (start / total_dur) as f32 * track_rect.width();
        let x1 = (track_rect.min.x + ((start + dur) / total_dur) as f32 * track_rect.width())
            .max(x0 + 2.0);
        let col = if muted {
            Color32::from_rgb(148, 156, 170)
        } else if edited {
            Color32::from_rgba_unmultiplied(34, 178, 194, 200)
        } else {
            Color32::from_rgba_unmultiplied(235, 134, 42, 200)
        };
        painter.rect_filled(
            Rect::from_min_max(
                Pos2::new(
                    x0.clamp(track_rect.min.x, track_rect.max.x),
                    track_rect.min.y + 4.0,
                ),
                Pos2::new(
                    x1.clamp(track_rect.min.x, track_rect.max.x),
                    track_rect.max.y - 4.0,
                ),
            ),
            1.0,
            col,
        );
    }

    // Draw draggable visible timeframe viewport thumb
    let thumb_x0 =
        track_rect.min.x + (editor.scroll_seconds / total_dur) as f32 * track_rect.width();
    let thumb_x1 = (track_rect.min.x + (visible_end / total_dur) as f32 * track_rect.width())
        .max(thumb_x0 + 18.0)
        .min(track_rect.max.x);
    let thumb_rect = Rect::from_min_max(
        Pos2::new(
            thumb_x0.clamp(track_rect.min.x, track_rect.max.x - 18.0),
            track_rect.min.y,
        ),
        Pos2::new(thumb_x1, track_rect.max.y),
    );
    painter.rect(
        thumb_rect,
        CornerRadius::same(3),
        Color32::from_rgba_unmultiplied(44, 112, 204, 48),
        Stroke::new(1.2, Color32::from_rgb(44, 112, 204)),
        egui::StrokeKind::Inside,
    );

    // Interactive click/drag on timeframe overview bar pans the visible timeframe smoothly
    let track_resp = ui.interact(
        track_rect,
        ui.scope_id().with("soralus_timeframe_overview"),
        Sense::click_and_drag(),
    );
    if (track_resp.clicked() || track_resp.dragged())
        && let Some(pos) = track_resp.interact_pointer_pos()
    {
        let frac = ((pos.x - track_rect.min.x) / track_rect.width().max(1.0)).clamp(0.0, 1.0);
        let target_center = f64::from(frac) * total_dur;
        let max_scroll = (total_dur - visible_dur).max(0.0);
        editor.scroll_seconds = (target_center - visible_dur * 0.5).clamp(0.0, max_scroll);
    }

    // Playhead indicator on overview bar
    let playhead_sec = shared.playhead_samples() as f64 / shared.sample_rate().max(1.0);
    let ph_x =
        track_rect.min.x + ((playhead_sec / total_dur).clamp(0.0, 1.0) as f32) * track_rect.width();
    painter.line_segment(
        [
            Pos2::new(ph_x, track_rect.min.y),
            Pos2::new(ph_x, track_rect.max.y),
        ],
        Stroke::new(1.5, Palette::PLAYHEAD),
    );

    // Visible timeframe readout on the right
    painter.line_segment(
        [readout_rect.left_top(), readout_rect.left_bottom()],
        Stroke::new(1.0, Palette::BORDER),
    );
    let range_text = format!(
        "{}–{} / {}",
        format_timecode(editor.scroll_seconds, false),
        format_timecode(visible_end, false),
        format_timecode(doc_dur.max(0.0), false)
    );
    painter.text(
        readout_rect.center(),
        Align2::CENTER_CENTER,
        range_text,
        FontId::monospace(9.0),
        Color32::from_rgb(168, 178, 196),
    );
}

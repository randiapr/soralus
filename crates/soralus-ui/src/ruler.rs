use crate::{Palette, SoralusEditorUi};
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use soralus_core::{AudioCommand, SoralusSharedState};

/// Width of the left piano-keyboard gutter (shared with `piano_roll.rs`).
pub(crate) const KEYBOARD_W: f32 = 58.0;
const RULER_H: f32 = 28.0;

pub(crate) fn draw_tempo_ruler(
    editor: &mut SoralusEditorUi,
    ui: &mut egui::Ui,
    shared: &SoralusSharedState,
) {
    let available = ui.available_width().max(200.0);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(available, RULER_H), Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    // Background & bottom border
    painter.rect_filled(rect, 0.0, Palette::BG_PANEL);
    painter.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0, Palette::BORDER),
    );

    // Left corner badge showing primary tempo & time signature
    let (bpm, (num, den), tempo_map) = shared.read_document(|doc| {
        let bpm = doc.tempo_map.bpm_at_seconds(0.0);
        let sig = doc.tempo_map.time_signature_at_beat(0.0);
        (bpm, sig, doc.tempo_map.clone())
    });

    let corner_rect = Rect::from_min_size(rect.min, Vec2::new(KEYBOARD_W, RULER_H));
    painter.rect_filled(corner_rect, 0.0, Color32::from_rgb(20, 22, 30));
    painter.text(
        corner_rect.center(),
        Align2::CENTER_CENTER,
        format!("{bpm:.0} {num}/{den}"),
        FontId::monospace(10.0),
        Palette::TEXT_MUTED,
    );

    let timeline_rect =
        Rect::from_min_max(Pos2::new(rect.min.x + KEYBOARD_W, rect.min.y), rect.max);

    // Click / drag on ruler seeks standalone playhead
    if (response.clicked() || response.dragged())
        && let Some(pos) = response.interact_pointer_pos()
        && pos.x >= timeline_rect.min.x
    {
        let sec = editor.scroll_seconds
            + f64::from(pos.x - timeline_rect.min.x) / f64::from(editor.px_per_second);
        let sample = (sec.max(0.0) * shared.sample_rate()).round() as i64;
        shared.send_audio_command(AudioCommand::StandaloneSeek(sample));
    }

    // Draw musical bar & beat ticks using `TempoMap`
    let visible_start_sec = editor.scroll_seconds;
    let visible_end_sec =
        visible_start_sec + f64::from(timeline_rect.width()) / f64::from(editor.px_per_second);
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
            timeline_rect.min.y + 4.0
        } else {
            timeline_rect.max.y - 8.0
        };
        painter.line_segment(
            [Pos2::new(x, tick_top), Pos2::new(x, timeline_rect.max.y)],
            Stroke::new(
                if is_bar { 1.2 } else { 0.8 },
                if is_bar {
                    Palette::GRID_BAR
                } else {
                    Palette::GRID_BEAT
                },
            ),
        );
        if is_bar {
            let bar_num = beat / beats_per_bar + 1;
            painter.text(
                Pos2::new(x + 4.0, timeline_rect.min.y + 4.0),
                Align2::LEFT_TOP,
                format!("{bar_num}"),
                FontId::monospace(10.0),
                Color32::from_rgb(190, 198, 215),
            );
        }
    }

    // Playhead triangle on ruler
    let playhead_sec = shared.playhead_samples() as f64 / shared.sample_rate().max(1.0);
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
}

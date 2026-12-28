use crate::{Palette, SoralusEditorUi, draw_brand_icon};
use egui::{Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use soralus_core::AraStatusSnapshot;

const VENDOR_NAME: &str = "Soralus Audio";
const SUPPORTED_FORMATS: &str = "Standalone · AU v2 · VST3 · AAX · CLAP";

/// Visibility state of the `About Soralus` modal dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AboutModalState {
    #[default]
    Closed,
    Open,
}

impl AboutModalState {
    pub(crate) const fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }

    pub(crate) const fn toggle(&mut self) {
        *self = match self {
            Self::Closed => Self::Open,
            Self::Open => Self::Closed,
        };
    }

    pub(crate) const fn close(&mut self) {
        *self = Self::Closed;
    }
}

fn draw_about_header(ui: &mut egui::Ui, version: &str) {
    ui.horizontal(|ui| {
        draw_brand_icon(ui, 36.0);
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 2.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("SORALUS")
                        .size(17.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                egui::Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(34, 178, 194, 34))
                    .stroke(Stroke::new(1.0, Palette::ACCENT_CYAN))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::symmetric(6, 1))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("v{version}"))
                                .size(11.0)
                                .monospace()
                                .strong()
                                .color(Palette::ACCENT_CYAN),
                        );
                    });
            });
            ui.label(
                RichText::new("Note-based vocal pitch, timing & harmonic editor")
                    .size(11.0)
                    .color(Palette::TEXT_MUTED),
            );
        });
    });
}

fn draw_about_metadata(
    ui: &mut egui::Ui,
    version: &str,
    license: &str,
    repository: &str,
    ara: &AraStatusSnapshot,
) {
    let text_primary = Color32::from_rgb(232, 236, 245);

    egui::Grid::new("soralus_about_info_grid")
        .num_columns(2)
        .spacing(Vec2::new(14.0, 5.0))
        .show(ui, |ui| {
            ui.label(
                RichText::new("Version")
                    .size(11.5)
                    .color(Palette::TEXT_MUTED),
            );
            ui.label(
                RichText::new(version)
                    .size(11.5)
                    .monospace()
                    .color(text_primary),
            );
            ui.end_row();

            ui.label(
                RichText::new("Vendor")
                    .size(11.5)
                    .color(Palette::TEXT_MUTED),
            );
            ui.label(RichText::new(VENDOR_NAME).size(11.5).color(text_primary));
            ui.end_row();

            ui.label(
                RichText::new("Formats")
                    .size(11.5)
                    .color(Palette::TEXT_MUTED),
            );
            ui.label(
                RichText::new(SUPPORTED_FORMATS)
                    .size(11.0)
                    .color(Color32::from_rgb(212, 218, 230)),
            );
            ui.end_row();

            ui.label(
                RichText::new("ARA 2.3")
                    .size(11.5)
                    .color(Palette::TEXT_MUTED),
            );
            if ara.connected {
                ui.label(
                    RichText::new(format!("● Connected ({})", ara.document_name))
                        .size(11.5)
                        .color(Palette::ACCENT_GREEN),
                );
            } else {
                ui.label(
                    RichText::new("○ Standby (Insert / Standalone)")
                        .size(11.5)
                        .color(Palette::ACCENT_ORANGE),
                );
            }
            ui.end_row();

            ui.label(
                RichText::new("License")
                    .size(11.5)
                    .color(Palette::TEXT_MUTED),
            );
            ui.label(RichText::new(license).size(11.5).color(text_primary));
            ui.end_row();

            ui.label(
                RichText::new("Source")
                    .size(11.5)
                    .color(Palette::TEXT_MUTED),
            );
            ui.hyperlink_to(
                RichText::new(repository.trim_start_matches("https://"))
                    .size(11.5)
                    .color(Palette::ACCENT_CYAN),
                repository,
            );
            ui.end_row();
        });
}

/// Render the centered `About Soralus` modal dialog displaying build version,
/// vendor, ARA 2 status, supported plugin formats, license, and repository link.
pub(crate) fn draw_about_modal(
    editor: &mut SoralusEditorUi,
    ctx: &egui::Context,
    ara: &AraStatusSnapshot,
) {
    let version = env!("CARGO_PKG_VERSION");
    let license = env!("CARGO_PKG_LICENSE");
    let repository = env!("CARGO_PKG_REPOSITORY");

    let mut close_requested = false;

    let modal_frame = egui::Frame::NONE
        .fill(Palette::BG_PANEL)
        .stroke(Stroke::new(1.2, Color32::from_rgb(66, 76, 98)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(18));

    let response = egui::Modal::new(egui::Id::NULL.with("soralus_about_modal"))
        .frame(modal_frame)
        .backdrop_color(Color32::from_rgba_unmultiplied(12, 15, 22, 165))
        .show(ctx, |ui| {
            ui.set_width(360.0);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);

            draw_about_header(ui, version);
            ui.separator();
            draw_about_metadata(ui, version, license, repository, ara);
            ui.separator();

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Press Esc or click outside to close")
                        .size(10.5)
                        .color(Palette::TEXT_MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close_requested = true;
                    }
                });
            });
        });

    if close_requested || response.should_close() {
        editor.about_modal.close();
    }
}

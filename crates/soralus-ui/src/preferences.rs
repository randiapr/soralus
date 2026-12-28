//! Preferences → Shortcuts dialog for customizing Soralus editing tool and note separation
//! keyboard shortcuts (with studio defaults and one-click reset).

use crate::{Palette, SoralusEditorUi};
use egui::{Color32, CornerRadius, Key, Margin, RichText, Stroke, Vec2};

/// A customizable keyboard shortcut binding (key + optional modifiers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShortcutBinding {
    pub key: Key,
    pub shift: bool,
    pub ctrl_or_cmd: bool,
    pub alt: bool,
}

impl ShortcutBinding {
    #[must_use]
    pub(crate) const fn plain(key: Key) -> Self {
        Self {
            key,
            shift: false,
            ctrl_or_cmd: false,
            alt: false,
        }
    }

    /// True if `input` recorded a fresh key press matching this binding and its modifiers.
    #[must_use]
    pub(crate) fn pressed(self, input: &egui::InputState) -> bool {
        if !input.key_pressed(self.key) {
            return false;
        }
        let m = input.modifiers;
        let cmd = m.command || m.ctrl;
        m.shift == self.shift && cmd == self.ctrl_or_cmd && m.alt == self.alt
    }

    /// Compact human-readable shortcut badge (e.g., `"F6"`, `"Shift+F6"`, `"Cmd/Ctrl+E"`).
    #[must_use]
    pub(crate) fn label(self) -> String {
        let mut out = String::new();
        if self.ctrl_or_cmd {
            out.push_str(if cfg!(target_os = "macos") {
                "Cmd+"
            } else {
                "Ctrl+"
            });
        }
        if self.alt {
            out.push_str("Alt+");
        }
        if self.shift {
            out.push_str("Shift+");
        }
        out.push_str(key_short_name(self.key));
        out
    }
}

/// Customizable shortcut actions exposed under `Preferences → Shortcuts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShortcutAction {
    ToolPitch,
    ToolTiming,
    ToolGain,
    ToolFormant,
    ToolNoteSeparation,
    ToolSeparationType,
    SeparateNote,
    SeparateNotesAsTrills,
    MergeNotes,
}

impl ShortcutAction {
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::ToolPitch => "Pitch Tool",
            Self::ToolTiming => "Timing Tool",
            Self::ToolGain => "Gain Tool",
            Self::ToolFormant => "Formant Tool",
            Self::ToolNoteSeparation => "Note Separation Tool",
            Self::ToolSeparationType => "Separation Type Tool",
            Self::SeparateNote => "Separate Note",
            Self::SeparateNotesAsTrills => "Separate Notes as Trills",
            Self::MergeNotes => "Merge Notes",
        }
    }
}

/// User-customizable editing tool & note-separation shortcut map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShortcutPreferences {
    pub tool_pitch: ShortcutBinding,
    pub tool_timing: ShortcutBinding,
    pub tool_gain: ShortcutBinding,
    pub tool_formant: ShortcutBinding,
    pub tool_note_separation: ShortcutBinding,
    /// Optional dedicated shortcut for Separation Type Tool. When `None` (default),
    /// pressing `tool_note_separation` (`F6`) twice in quick succession selects it.
    pub tool_separation_type: Option<ShortcutBinding>,
    /// Optional shortcut for context command "Separate Note".
    pub separate_note: Option<ShortcutBinding>,
    /// Optional shortcut for context command "Separate Notes as Trills".
    pub separate_notes_as_trills: Option<ShortcutBinding>,
    /// Optional shortcut for context command "Merge Notes".
    pub merge_notes: Option<ShortcutBinding>,
}

impl Default for ShortcutPreferences {
    fn default() -> Self {
        Self {
            tool_pitch: ShortcutBinding::plain(Key::Num1),
            tool_timing: ShortcutBinding::plain(Key::Num2),
            tool_gain: ShortcutBinding::plain(Key::Num3),
            tool_formant: ShortcutBinding::plain(Key::Num4),
            tool_note_separation: ShortcutBinding::plain(Key::F6),
            tool_separation_type: None,
            separate_note: None,
            separate_notes_as_trills: None,
            merge_notes: None,
        }
    }
}

impl ShortcutPreferences {
    /// Collect all `egui::Key`s currently bound so `truce-egui` claims them from the host DAW.
    #[must_use]
    pub(crate) fn claimed_keys(&self) -> Vec<Key> {
        let mut keys = vec![
            self.tool_pitch.key,
            self.tool_timing.key,
            self.tool_gain.key,
            self.tool_formant.key,
            self.tool_note_separation.key,
            Key::Num5,
        ];
        for opt in [
            self.tool_separation_type,
            self.separate_note,
            self.separate_notes_as_trills,
            self.merge_notes,
        ] {
            if let Some(b) = opt
                && !keys.contains(&b.key)
            {
                keys.push(b.key);
            }
        }
        keys
    }

    #[must_use]
    pub(crate) fn binding_display(&self, action: ShortcutAction) -> String {
        match action {
            ShortcutAction::ToolPitch => self.tool_pitch.label(),
            ShortcutAction::ToolTiming => self.tool_timing.label(),
            ShortcutAction::ToolGain => self.tool_gain.label(),
            ShortcutAction::ToolFormant => self.tool_formant.label(),
            ShortcutAction::ToolNoteSeparation => self.tool_note_separation.label(),
            ShortcutAction::ToolSeparationType => self.tool_separation_type.map_or_else(
                || format!("{}×2", self.tool_note_separation.label()),
                ShortcutBinding::label,
            ),
            ShortcutAction::SeparateNote => self
                .separate_note
                .map_or_else(|| "Unassigned".to_owned(), ShortcutBinding::label),
            ShortcutAction::SeparateNotesAsTrills => self
                .separate_notes_as_trills
                .map_or_else(|| "Unassigned".to_owned(), ShortcutBinding::label),
            ShortcutAction::MergeNotes => self
                .merge_notes
                .map_or_else(|| "Unassigned".to_owned(), ShortcutBinding::label),
        }
    }

    pub(crate) fn set_binding(&mut self, action: ShortcutAction, binding: ShortcutBinding) {
        match action {
            ShortcutAction::ToolPitch => self.tool_pitch = binding,
            ShortcutAction::ToolTiming => self.tool_timing = binding,
            ShortcutAction::ToolGain => self.tool_gain = binding,
            ShortcutAction::ToolFormant => self.tool_formant = binding,
            ShortcutAction::ToolNoteSeparation => self.tool_note_separation = binding,
            ShortcutAction::ToolSeparationType => self.tool_separation_type = Some(binding),
            ShortcutAction::SeparateNote => self.separate_note = Some(binding),
            ShortcutAction::SeparateNotesAsTrills => self.separate_notes_as_trills = Some(binding),
            ShortcutAction::MergeNotes => self.merge_notes = Some(binding),
        }
    }

    pub(crate) fn clear_optional_binding(&mut self, action: ShortcutAction) {
        match action {
            ShortcutAction::ToolSeparationType => self.tool_separation_type = None,
            ShortcutAction::SeparateNote => self.separate_note = None,
            ShortcutAction::SeparateNotesAsTrills => self.separate_notes_as_trills = None,
            ShortcutAction::MergeNotes => self.merge_notes = None,
            _ => {}
        }
    }
}

/// Visibility & key-capture state for the `Preferences` modal dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PreferencesModalState {
    #[default]
    Closed,
    Open {
        capturing: Option<ShortcutAction>,
    },
}

impl PreferencesModalState {
    #[must_use]
    pub(crate) const fn is_open(self) -> bool {
        matches!(self, Self::Open { .. })
    }

    #[must_use]
    pub(crate) const fn is_capturing(self) -> bool {
        matches!(self, Self::Open { capturing: Some(_) })
    }

    pub(crate) const fn toggle(&mut self) {
        *self = match self {
            Self::Closed => Self::Open { capturing: None },
            Self::Open { .. } => Self::Closed,
        };
    }

    pub(crate) const fn close(&mut self) {
        *self = Self::Closed;
    }
}

const CAPTURABLE_KEYS: &[Key] = &[
    Key::A,
    Key::B,
    Key::C,
    Key::D,
    Key::E,
    Key::F,
    Key::G,
    Key::H,
    Key::I,
    Key::J,
    Key::K,
    Key::L,
    Key::M,
    Key::N,
    Key::O,
    Key::P,
    Key::Q,
    Key::R,
    Key::S,
    Key::T,
    Key::U,
    Key::V,
    Key::W,
    Key::X,
    Key::Y,
    Key::Z,
    Key::Num0,
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
    Key::Num9,
    Key::F1,
    Key::F2,
    Key::F3,
    Key::F4,
    Key::F5,
    Key::F6,
    Key::F7,
    Key::F8,
    Key::F9,
    Key::F10,
    Key::F11,
    Key::F12,
];

#[must_use]
const fn key_short_name(key: Key) -> &'static str {
    match key {
        Key::Num0 => "0",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        Key::Num9 => "9",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::A => "A",
        Key::B => "B",
        Key::C => "C",
        Key::D => "D",
        Key::E => "E",
        Key::F => "F",
        Key::G => "G",
        Key::H => "H",
        Key::I => "I",
        Key::J => "J",
        Key::K => "K",
        Key::L => "L",
        Key::M => "M",
        Key::N => "N",
        Key::O => "O",
        Key::P => "P",
        Key::Q => "Q",
        Key::R => "R",
        Key::S => "S",
        Key::T => "T",
        Key::U => "U",
        Key::V => "V",
        Key::W => "W",
        Key::X => "X",
        Key::Y => "Y",
        Key::Z => "Z",
        _ => "Key",
    }
}

/// Render the centered `Preferences → Shortcuts` modal dialog allowing users to inspect
/// and customize Editing Tools, Note Separation Tools, and Note Separation command shortcuts.
#[allow(clippy::too_many_lines)]
pub(crate) fn draw_preferences_modal(editor: &mut SoralusEditorUi, ctx: &egui::Context) {
    let PreferencesModalState::Open { mut capturing } = editor.preferences_modal else {
        return;
    };

    // Handle active key-capture before drawing rows.
    if let Some(target_action) = capturing {
        truce_egui::claim_keys(ctx, CAPTURABLE_KEYS);
        truce_egui::claim_keys(ctx, &[Key::Escape, Key::Backspace, Key::Delete]);
        ctx.input(|i| {
            if i.key_pressed(Key::Escape) {
                capturing = None;
            } else if i.key_pressed(Key::Backspace) || i.key_pressed(Key::Delete) {
                editor.shortcuts.clear_optional_binding(target_action);
                capturing = None;
            } else {
                for &k in CAPTURABLE_KEYS {
                    if i.key_pressed(k) {
                        let binding = ShortcutBinding {
                            key: k,
                            shift: i.modifiers.shift,
                            ctrl_or_cmd: i.modifiers.command || i.modifiers.ctrl,
                            alt: i.modifiers.alt,
                        };
                        editor.shortcuts.set_binding(target_action, binding);
                        capturing = None;
                        break;
                    }
                }
            }
        });
    }

    let mut close_requested = false;
    let modal_frame = egui::Frame::NONE
        .fill(Palette::BG_PANEL)
        .stroke(Stroke::new(1.2, Color32::from_rgb(66, 76, 98)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16));

    let response = egui::Modal::new(egui::Id::NULL.with("soralus_preferences_modal"))
        .frame(modal_frame)
        .backdrop_color(Color32::from_rgba_unmultiplied(12, 15, 22, 165))
        .show(ctx, |ui| {
            ui.set_width(430.0);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Preferences")
                        .size(16.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new("›  Shortcuts  ›  Editing Tools")
                        .size(11.5)
                        .color(Palette::ACCENT_CYAN),
                );
            });
            ui.label(
                RichText::new(
                    "Click a shortcut to rebind. Press Backspace to clear optional bindings, or Esc to cancel.",
                )
                .size(10.5)
                .color(Palette::TEXT_MUTED),
            );
            ui.separator();

            let draw_section = |ui: &mut egui::Ui,
                                title: &str,
                                actions: &[ShortcutAction],
                                shortcuts: &ShortcutPreferences,
                                capturing: &mut Option<ShortcutAction>| {
                ui.label(
                    RichText::new(title)
                        .size(11.0)
                        .strong()
                        .color(Color32::from_rgb(198, 208, 226)),
                );
                egui::Grid::new(format!("soralus_prefs_grid_{title}"))
                    .num_columns(2)
                    .min_col_width(220.0)
                    .spacing(Vec2::new(12.0, 4.0))
                    .show(ui, |ui| {
                        for &action in actions {
                            ui.label(
                                RichText::new(action.label())
                                    .size(11.5)
                                    .color(Color32::from_rgb(228, 232, 242)),
                            );
                            let is_cap = *capturing == Some(action);
                            let text = if is_cap {
                                RichText::new("Press keys…")
                                    .monospace()
                                    .size(11.0)
                                    .color(Palette::ACCENT_CYAN)
                            } else {
                                RichText::new(shortcuts.binding_display(action))
                                    .monospace()
                                    .size(11.0)
                                    .color(Color32::from_rgb(220, 226, 238))
                            };
                            let btn = egui::Button::new(text)
                                .min_size(Vec2::new(136.0, 22.0))
                                .selected(is_cap);
                            if ui.add(btn).clicked() {
                                *capturing = if is_cap { None } else { Some(action) };
                            }
                            ui.end_row();
                        }
                    });
            };

            draw_section(
                ui,
                "Editing Tools",
                &[
                    ShortcutAction::ToolPitch,
                    ShortcutAction::ToolTiming,
                    ShortcutAction::ToolGain,
                    ShortcutAction::ToolFormant,
                ],
                &editor.shortcuts,
                &mut capturing,
            );
            ui.add_space(4.0);
            draw_section(
                ui,
                "Note Separation Tools",
                &[
                    ShortcutAction::ToolNoteSeparation,
                    ShortcutAction::ToolSeparationType,
                ],
                &editor.shortcuts,
                &mut capturing,
            );
            ui.add_space(4.0);
            draw_section(
                ui,
                "Note Separation Commands",
                &[
                    ShortcutAction::SeparateNote,
                    ShortcutAction::SeparateNotesAsTrills,
                    ShortcutAction::MergeNotes,
                ],
                &editor.shortcuts,
                &mut capturing,
            );

            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .button("Reset Defaults")
                    .on_hover_text("Restore all default editing tool and separation shortcuts")
                    .clicked()
                {
                    editor.shortcuts = ShortcutPreferences::default();
                    capturing = None;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close_requested = true;
                    }
                });
            });
        });

    if close_requested || (response.should_close() && capturing.is_none()) {
        editor.preferences_modal.close();
    } else {
        editor.preferences_modal = PreferencesModalState::Open { capturing };
    }
}

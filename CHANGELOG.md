# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.0] - 2026-12-28

### Added

- **Note Separation Tools & Separation Type Sub-Tool (`soralus-core`, `soralus-ui`)**
  - Added the **Note Separation Tool** (`F6` / `5`) to insert separations on double-click (recalculating each new note's musical pitch center), drag separations horizontally with lossless COLA harmonic partitioning, and remove/merge separations on double-click.
  - Added the **Separation Type Tool** (`F6` pressed twice in quick succession or toolbar `▾` menu) to toggle consecutive note boundaries between **Soft** (thin vertical line + continuous pitch-curve bridge) and **Hard** (bracket indicators, independent notes), enforcing original-hard lock rules and the Percussive algorithm exception.
  - Added multi-note selection (`Shift`/`Cmd`/`Ctrl`+click, marquee box-select, `Cmd`/`Ctrl`+`A`) with synchronized multi-note separation moves/removals, simultaneous splitting across overlapping Polyphonic DNA notes, and a multi-selection inspector bar.
  - Added Note Editor context menu commands: **Separate Note** (automatic optimal interior split), **Separate Notes as Trills** (pitch-curve slope slicing into hill & valley notes, enabled exclusively in `Melodic` mode), and **Merge Notes** (single-note merge with the following note, disabled when multiple notes are selected).
  - Added Soft-linked end-edge timing stretching in the Timing tool (`adjust_note_end_timing`) and real-time raised-cosine pitch, formant, and gain transitions across soft separations in `RenderEngine`.
  - Extended archive persistence (`PersistedEdits` v3, backward-compatible with v1/v2) to retain note separation states.
- **Preferences → Shortcuts & About Modals (`soralus-ui`)**
  - Added a **Preferences → Shortcuts** modal (`Prefs` header button and context menu) with studio defaults, interactive key-capture rebinding for Editing Tools, Note Separation Tools, and Note Separation Commands, and one-click Reset Defaults.
  - Added an **About Soralus** modal dialog displaying version, vendor, supported plugin formats, ARA 2.3 connection state, license, and repository link.
- **MCP Server Note Separation Parity (`soralus-mcp`)**
  - Added 6 new MCP tools: `list_note_separations`, `separate_note`, `separate_notes_as_trills`, `move_note_separation`, `merge_notes`, and `set_separation_type`.

### Fixed

- **Soft-Boundary Mid-Note Phase-Discontinuity Clicks (`soralus-core`)**
  - Made `identity_harmonic` in `RenderEngine` a whole-blob invariant (`blob_has_soft_neighbor_delta`) and aligned `apply_soft_transitions` with `HarmonicTrack`'s 50% COLA crossfade midpoint (`window_size / 2`), eliminating single-sample phase-jump clicks when an unedited note borders edited soft-separated neighbors.

## [0.3.0] - 2026-12-28

### Added

- **All-in-One Native Installers (`.dmg` & `.exe`)**
  - Replaced separate `*-plugins.zip` and `*-standalone.zip` release archives with unified installers (`soralus-<tag>-macos-arm64.dmg` containing a multi-component macOS `Install Soralus.pkg`, and `soralus-<tag>-windows-x86_64.exe` built via Inno Setup) bundling the desktop app and all DAW plugins with selectable components.
- **Interactive Editor Ergonomics (`soralus-ui` & `soralus-core`)**
  - Real-time piano keyboard auditioning on click and vertical glissando drag with a zero-allocation 4-harmonic reference tone and live key highlighting.
  - Centered floating loading & vocal-analysis progress bar overlay (plus inspector status readout) with background thread re-analysis when switching Vocal Mode or Input Type.
  - `Enter` shortcut (Return-to-Zero) to jump the playhead cursor and timeline scroll back to `0:00`, and `truce_egui::claim_keys` registration so all editor shortcuts work reliably in desktop and plugin windows.

### Changed

- **Bright Daylight Piano-Roll & Timeline Theme (`soralus-ui`)**
  - Switched the piano-roll lanes, top ruler, and bottom overview strip to a high-contrast bright studio palette with dark blob borders, clipped labels, crisp grid lines, and legible sibilance bands.
- **Package Identifiers, Binary Naming & Dependencies**
  - Migrated reverse-DNS bundle, installer, `truce.toml` vendor, and ARA 2 identifiers to `com.apraware.soralus`.
  - Renamed the desktop app binary target from `soralus-standalone` to `soralus` and removed confusing "standalone" labels from installers and release notes.
  - Upgraded `thiserror` (`2.0.24` → `2.0.27`) and `tokio` (`1.55.0` → `1.55.1`).

### Fixed

- **Click-Free Legato Pitch-Shifting (`soralus-core`)**
  - Eliminated boundary "bip/cut" clicks on edited vocal blobs by switching `synthesize_exact_harmonic_blob` to constant Hann COLA gain normalization, extending blob support to full COLA width, pairing harmonic resynthesis with the exact complementary `cola_blob_envelope()`, and guarding formant interpolation against dropout frames.
- **Playhead Seeking, Scrubbing & Desktop Transport (`soralus-plugin`, `soralus-core`, `soralus-ui`)**
  - Fixed `truce-standalone`'s `Space` transport overriding seekable local playback in the desktop app, preventing playhead marker adjustments from being ignored.
  - Reset stale loop bounds on file switch / sample-rate change, paused playback smoothly while scrubbing the playhead marker, and enabled dragging the playhead line directly on the piano-roll canvas.
- **Snap Pitch Dragging & Voice Pool Safety (`soralus-ui`, `soralus-core`)**
  - Fixed `Snap` pitch dragging to snap absolute MIDI pitch (`+0¢`) so off-pitch detected notes sit centered inside their semitone lanes instead of crossing horizontal grid lines.
  - Fixed an `i64` subtraction overflow in `RenderEngine::acquire_voice_slot` after seeking/stopping an active harmonic voice.

## [0.2.0] - 2026-12-27

### Added

- **Vocal Spectral DSP Engine (`soralus-core`)**
  - Pure-Rust, zero-new-dependency radix-2 FFT/IFFT and zero-phase STFT pipeline (`#![forbid(unsafe_code)]`).
  - Pitched vs. unpitched sibilance/breath separation (`x(t) = sum_n h_n(t) + r(t)`) keeping consonants ("S", "SH", "T", "K", breaths, plosives) at their natural pitch when shifting notes.
  - True harmonic & overtone modeling with 32-bin vocal tract formant envelope (`75 Hz–12 kHz`), preserving vocal formants across wide intervals and enabling independent per-note and global formant shifting.
  - Direct Note Access (DNA) polyphonic vocal separation (`PolyphonicDna`) with shared-overtone energy partitioning for muting, retuning, and shaping individual singers inside overlapping vocal harmonies.
  - Perceptually weighted Musical Pitch Center calculation focusing on the stable voiced body rather than attack scoops or tail droops.
  - Vocal Rhythm / Rap (`Percussive`) transient-preserving onset slicing.
  - Core Vocal Pitch-Correction Knobs: **Retune Speed** (`0–400 ms`), **Humanize** (`0–100%`), **Flex-Tune / Natural Vibrato** (`0–100%`), **Formant / Throat Length** (`-12..+12 st`), and **Input Type** (`Voice`, `Alto-Tenor`, `Soprano`, `Low Male`) with spectral fundamental confirmation.
  - Lock-free RT Insert Transfer Capture queue for FL Studio and non-ARA DAW tracks, plus `load_demo_vocal_harmony` and formant-shaped `load_demo_melody`.
- **Multi-DAW Interactive UI (`soralus-ui`)**
  - 2-band studio layout responsive down to `780×380` for Logic Pro, Pro Tools, Cubase Lower Zone, and FL Studio.
  - Dedicated 6-knob Core Pitch-Correction Deck (`Retune`, `Human`, `Flex`, `Center`, `Formant`, `Out`) + stereo meter, `Input Type` selector, `Lead` / `Rhythm` / `DNA` vocal mode switch, `● Transfer` capture button, `Formant` drag tool, per-note Mute & Formant inspector controls, sibilance bands, and right-click context menu.
  - Cursor-anchored horizontal time zoom (`30–1400 px/s`) and vertical pitch zoom (`10–56 px/semitone`), dual Bars + Timeframe (`M:SS.t`) ruler, interactive bottom Timeframe Overview minimap scrollbar, and hover timecode/pitch readout.
- **Branding, Packaging & CI/CD**
  - Soralus icon suite (`assets/soralus-icon.png`, `assets/soralus.icns`, `assets/soralus.ico`, `assets/soralus-icon.svg`) and in-app vector brand mark.
  - Automatic `cargo-truce` bootstrap in `justfile` for `just install-daw` and bundling recipes.
  - GitHub Actions workflows for mandatory PR CI checks, automatic Draft Releases on `main`, and macOS/Windows release binaries.

## [0.1.0] - 2026-12-27

### Added

- **Workspace & Build Tooling**
  - Initialized multi-crate Rust workspace (`edition = "2024"`, `rust-version = "1.95.0"`).
  - Added `truce.toml` plugin bundle metadata and `justfile` recipes for formatting, linting, testing, multi-format builds, DAW bundling, and validation.
- **`soralus-core`**
  - Host-agnostic document model (`Document`, audio sources, regions, note blobs) and `TempoMap`.
  - YIN pitch detection and onset-based note-blob analyzer.
  - Lock-free granular pitch-shift renderer.
  - Standalone audio file decoding via `symphonia` (WAV, FLAC, MP3, OGG/Vorbis, AIFF).
- **`soralus-ara`**
  - Pure-Rust ARA 2.3 factory and document controller built on `ara2-bridge`.
  - Off-thread `HostAudioReader` and `HostContentReader` integration.
  - Extension bindings for `PlaybackRenderer`, `EditorRenderer`, and `EditorView`.
  - ARA 2 conformance test suite.
- **`soralus-ui`**
  - Resizable `egui` piano-roll note-blob editor.
  - Beat/tempo ruler, transport and file toolbar, blob inspector, and ARA 2 status HUD.
- **`soralus-plugin`**
  - Multi-format DAW plugin target (`VST3`, `AU v2`, `AAX`, `CLAP`) built on `truce` with ARA 2 C/C++ shims.
  - Standalone desktop application target (`soralus-standalone`).
- **`soralus-mcp`**
  - Model Context Protocol (MCP) stdio server (`rmcp`) exposing audio loading/analysis, note-blob listing and editing, scale auto-tune, transposition, tempo-grid timing quantization, JSON edit import/export, and offline 32-bit float WAV rendering.

[0.4.0]: https://github.com/randiapr/soralus/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/randiapr/soralus/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/randiapr/soralus/releases/tag/v0.2.0
[0.1.0]: https://github.com/randiapr/soralus/releases/tag/v0.1.0

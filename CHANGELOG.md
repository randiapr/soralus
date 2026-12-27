# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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

[0.2.0]: https://github.com/randiapr/soralus/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/randiapr/soralus/releases/tag/v0.1.0

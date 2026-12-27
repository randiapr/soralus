# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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

[0.1.0]: https://github.com/randiapr/soralus/releases/tag/v0.1.0

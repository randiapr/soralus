<p align="center">
  <img src="assets/soralus-icon.png" alt="Soralus Vocal Audio Editor Icon" width="128" height="128" />
</p>

# soralus

ARA 2 Vocal-Focused Note-Based Audio Editing Software in Rust (`egui` + `truce` + `ara2-bridge`).

Runs **Standalone** or inside DAWs (**AU v2**, **VST3**, **AAX**, and **CLAP**) with **ARA 2.3** support so compatible hosts share timeline, tempo, musical context, and random-access audio data directly without real-time audio transfer.

## Workspace Crates

- [`crates/soralus-core`](crates/soralus-core): Host-agnostic document model, tempo map, YIN pitch/onset note-blob analyzer, lock-free granular pitch-shift renderer, and standalone audio file decoder (`symphonia`).
- [`crates/soralus-ara`](crates/soralus-ara): Pure-Rust ARA 2.3 factory, document controller, off-thread `HostAudioReader` / `HostContentReader`, extension binding (`PlaybackRenderer`, `EditorRenderer`, `EditorView`), and `ara2-bridge-testkit` conformance tests.
- [`crates/soralus-ui`](crates/soralus-ui): Resizable `egui 0.37` piano-roll note-blob editor, beat/tempo ruler, transport/file toolbar, blob inspector, and ARA 2 status HUD.
- [`crates/soralus-plugin`](crates/soralus-plugin): Multi-format plugin (`cdylib`/`staticlib`) and `soralus-standalone` binary built on `truce`.
- [`crates/soralus-mcp`](crates/soralus-mcp): AI-enabled Model Context Protocol (MCP) server (`rmcp`) exposing audio analysis, scale auto-tune, timing quantization, note-blob editing, and offline WAV rendering over stdio.

## Quick Start

```bash
# Run all unit, DSP, ARA 2 conformance, and plugin tests
cargo test --workspace

# Run standalone app (macOS)
cargo run -p soralus-plugin --features standalone --bin soralus-standalone

# Build individual plugin format cdylibs
cargo build -p soralus-plugin --features vst3
cargo build -p soralus-plugin --features au
cargo build -p soralus-plugin --features aax
```

## Bundling DAW Formats (macOS)

Install `cargo-truce` from crates.io:

```bash
cargo install cargo-truce
cargo truce build --vst3 --au2
# Validate AU v2 bundle on macOS:
auval -v aufx Srlu Srlu
# AAX bundle (requires Avid AAX SDK; see crates/soralus-plugin/aax/SoralusAAX_ARA.hpp for ARA-in-AAX):
# AAX_SDK_PATH=/path/to/aax-sdk cargo truce build --aax
```

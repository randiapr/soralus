# Soralus development task runner
# Run `just` or `just --list` to see all available recipes.

set shell := ["zsh", "-cu"]

# Default recipe: list available tasks
default:
    @just --list

# --- Quality & Testing ---

# Format all workspace code
fmt:
    cargo fmt --all

# Check formatting without modifying files
fmt-check:
    cargo fmt --all -- --check

# Run clippy with pedantic lints treated as errors
clippy:
    cargo clippy --workspace --all-targets -- -D warnings

# Run all workspace unit and integration tests
test:
    cargo test --workspace

# Run tests for a single crate (e.g. `just test-crate soralus-core`)
test-crate crate:
    cargo test -p {{crate}}

# Run ARA 2 conformance tests specifically
test-ara:
    cargo test -p soralus-ara

# Run MCP AI server tests specifically
test-mcp:
    cargo test -p soralus-mcp

# Fast type-check across the entire workspace
check:
    cargo check --workspace --all-targets

# Full local CI gate: format, lint, tests, and every format target build
ci: fmt-check clippy test build-all

# --- Running ---

# Launch Soralus standalone desktop app (egui + cpal)
run-standalone:
    cargo run -p soralus-plugin --features standalone --bin soralus-standalone

# Launch Soralus AI-enabled MCP server over stdio
run-mcp:
    cargo run -p soralus-mcp --bin soralus-mcp

# --- Building Targets ---

# Build standalone binary
build-standalone:
    cargo build -p soralus-plugin --features standalone --bin soralus-standalone

# Build VST3 (+ ARA 2 COM proxy) cdylib
build-vst3:
    cargo build -p soralus-plugin --no-default-features --features vst3

# Build Audio Unit v2 (+ ARA 2 property proxy) cdylib (macOS)
build-au:
    cargo build -p soralus-plugin --no-default-features --features au

# Build AAX (+ ARA 2 C ABI bridge) cdylib
build-aax:
    cargo build -p soralus-plugin --no-default-features --features aax

# Build CLAP cdylib
build-clap:
    cargo build -p soralus-plugin --no-default-features --features clap

# Build AI MCP stdio server binary
build-mcp:
    cargo build -p soralus-mcp --bin soralus-mcp

# Build all standalone, DAW plugin format, and MCP targets
build-all: build-standalone build-vst3 build-au build-aax build-clap build-mcp

# --- DAW Packaging & Validation ---

# Ensure cargo-truce matching the workspace truce version is installed
_ensure-truce:
    @command -v cargo-truce >/dev/null 2>&1 || cargo install cargo-truce --version 7.0.2 --locked

# Bundle VST3 and AU v2 into target/bundles/
bundle: _ensure-truce
    cargo truce build --vst3 --au2

# Bundle VST3, AU v2, and CLAP into target/bundles/
bundle-all: _ensure-truce
    cargo truce build --vst3 --au2 --clap

# Bundle AAX (requires AAX_SDK_PATH environment variable)
bundle-aax: _ensure-truce
    cargo truce build --aax

# Build and install VST3 + AU v2 into system/user macOS plugin directories
install-daw: _ensure-truce
    cargo truce install --vst3 --au2

# Validate installed macOS AU v2 bundle with Apple's auval
validate-au:
    auval -v aufx Srlu Srlu

# Run full cargo-truce format validation (auval / pluginval / clap-validator)
validate: _ensure-truce
    cargo truce validate

# Clean Cargo build artifacts
clean:
    cargo clean

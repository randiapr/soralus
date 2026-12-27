#![forbid(unsafe_code)]

//! AI-enabled Model Context Protocol (MCP) server for Soralus.
//!
//! Exposes Soralus's note-blob audio editing engine (`soralus-core`) over MCP
//! so AI coding and music-production assistants can load audio files, inspect
//! detected pitch/timing blobs, auto-tune to musical scales, transpose,
//! quantize to the `TempoMap` grid, export/import ARA-compatible edit JSON,
//! and offline-render edited WAV files.

pub mod scale;
pub mod server;

pub use scale::{MusicalScale, parse_root_pitch_class, snap_midi_to_scale};
pub use server::SoralusMcpServer;

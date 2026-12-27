# soralus-mcp

AI-enabled [Model Context Protocol (MCP)](https://modelcontextprotocol.io) server for **Soralus**, built on the official Rust `rmcp` SDK and `soralus-core`.

## Tools

| Tool | Description |
| --- | --- |
| `get_session_info` | Inspect document name, ARA 2 status, tempo, time signature, sources, regions, and note count |
| `load_audio_file` | Decode & YIN pitch-analyze a local WAV, FLAC, MP3, OGG, or AIFF file into note blobs |
| `load_demo_melody` | Load the built-in 5-note melody (`C4–E4–G4–A4–C5`) for immediate testing |
| `list_note_blobs` | List all detected/edited note blobs (MIDI pitch, note name, timing, beats, gain) |
| `edit_note_blob` | Adjust a single blob's pitch shift, fine cents, timing offset (ms), or gain (dB) |
| `auto_tune_to_scale` | Snap note blobs into a musical key & scale (`major`, `natural_minor`, `pentatonic_*`, `dorian`, `mixolydian`, etc.) |
| `transpose_notes` | Transpose all or selected blobs by a semitone interval |
| `quantize_timing` | Quantize note onsets onto the session `TempoMap` beat grid |
| `set_tempo` | Set standalone session BPM and time signature |
| `reset_all_edits` | Reset all note blob edits back to original detected audio |
| `export_edits_json` / `import_edits_json` | Export/import ARA-compatible JSON edit state |
| `render_wav` | Offline-render the edited audio timeline to a stereo 32-bit float WAV file |

## Running over stdio

```bash
cargo run -p soralus-mcp --bin soralus-mcp
```

Example MCP client config:

```json
{
  "mcpServers": {
    "soralus": {
      "command": "cargo",
      "args": ["run", "--quiet", "-p", "soralus-mcp", "--bin", "soralus-mcp"]
    }
  }
}
```

# AGENTS.md

This file provides repository guidance for AI coding agents working in this codebase.

soralus is an industry-standard, note-based audio editing software that analyzes recordings and displays individual notes as visual "blobs" on a piano-roll-style grid so you can reshape pitch, timing, phrasing, and harmonic content with natural-sounding precision.

## RTK (Rust Token Killer) - Token-Optimized Commands

### Golden Rule

**Always prefix commands with `rtk`**. RTK use dedicated filter if exist. Else pass through unchanged. RTK always safe.

**Important**: Even chains with `&&`, use `rtk`:

#### ❌ Wrong

git add . && git commit -m "msg" && git push

#### ✅ Correct

rtk git add . && rtk git commit -m "msg" && rtk git push

## File Reading & Text Replacement Rules

### Reading Files

- **Never run `rtk read --range`** (it does not exist and triggers `/usr/bin/read` errors on macOS).
- Prefer your native `view_file` tool for inspecting files and line ranges.
- When reading files via terminal commands:
  - Read top of file: `head -n <lines> <file>`.
  - Read bottom of file: `tail -n <lines> <file>`.
  - Read a specific line range: `awk 'NR>=<start> && NR<=<end>' <file>` or `sed -n '<start>,<end>p' <file>`.

### Editing & Replacing Text

- **Never use `sed -i` or `sed --in-place`** to modify files.
- For targeted edits in a single file, use native file tools (`replace_file_content`, `multi_replace_file_content`, or `write_to_file`).
- If `replace_file_content` fails to match whitespace, run `view_file` on the target lines and retry the native tool.
- For bulk find-and-replace across one or multiple files in the terminal, use **`sd`**:
  - Regex replace: `sd 'pattern' 'replacement' <file>`
  - Literal string replace (no escaping needed): `sd -F 'exact_string' 'replacement' <file>`
  - Multi-file replace: `fd -e <ext> -X sd 'old' 'new'`

## Commit messages and pull requests

Do NOT add AI/agent attribution trailers or generator footers to commit messages or pull requests, including:

- Any `Co-Authored-By:` line for an AI model or coding agent (Claude, Codex, Copilot, Cursor, Gemini, etc.)
- Any `Generated with …` / `🤖 Generated with …` footer
- Any line containing `noreply@anthropic.com` or similar AI bot/noreply addresses
- Unrelated mentions of `CLAUDE.md` or local agent tooling

These trailers are unwanted in this repo's history (and may be stripped by a local `commit-msg` hook). Omit them entirely; do not add them expecting a hook to clean up.

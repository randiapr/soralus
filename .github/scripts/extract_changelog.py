#!/usr/bin/env python3
"""Extract release metadata and notes from CHANGELOG.md and validate against Cargo.toml."""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

HEADING_RE = re.compile(
    r"^## \[(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\](?:\s*-\s*(.*))?$"
)
ANY_SECTION_RE = re.compile(r"^## \[")
REF_LINK_RE = re.compile(r"^\[([^\]]+)\]:\s+(\S+)\s*$")

DOWNLOADS_NOTE = (
    "### Downloads\n"
    "Publishing this draft release automatically triggers the **Release Binaries** "
    "workflow to build and attach all-in-one installers (Desktop App + DAW plugins) "
    "and MCP server binaries for macOS (`.dmg` with `Soralus.app`, VST3, AU v2, CLAP) "
    "and Windows (`.exe` with `Soralus.exe`, VST3, CLAP), plus `soralus-mcp` and `SHA256SUMS.txt`."
)


def parse_cargo_workspace_version(cargo_toml: Path) -> str:
    in_workspace_pkg = False
    for raw_line in cargo_toml.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if line.startswith("[") and line.endswith("]"):
            in_workspace_pkg = line == "[workspace.package]"
            continue
        if in_workspace_pkg:
            match = re.match(r'^version\s*=\s*"([^"]+)"', line)
            if match:
                return match.group(1)
    raise ValueError(f"Could not find [workspace.package] version in {cargo_toml}")


def parse_changelog(
    changelog: Path, target_version: str | None = None
) -> tuple[str, str, str | None]:
    lines = changelog.read_text(encoding="utf-8").splitlines()

    ref_links: dict[str, str] = {}
    for line in lines:
        match = REF_LINK_RE.match(line)
        if match:
            ref_links[match.group(1)] = match.group(2)

    sections: list[tuple[str, list[str]]] = []
    current_version: str | None = None
    current_body: list[str] = []

    for line in lines:
        heading_match = HEADING_RE.match(line)
        if heading_match:
            if current_version is not None:
                sections.append((current_version, current_body))
            current_version = heading_match.group(1)
            current_body = []
            continue

        if current_version is not None:
            if ANY_SECTION_RE.match(line) or REF_LINK_RE.match(line):
                sections.append((current_version, current_body))
                current_version = None
                current_body = []
                continue
            current_body.append(line)

    if current_version is not None:
        sections.append((current_version, current_body))

    if not sections:
        raise ValueError(f"No semver release sections found in {changelog}")

    if target_version is not None:
        normalized = target_version.lstrip("v")
        for version, body_lines in sections:
            if version == normalized:
                body = "\n".join(body_lines).strip()
                return version, body, ref_links.get(version)
        raise ValueError(
            f"Version {normalized} not found in {changelog} "
            f"(available: {', '.join(v for v, _ in sections)})"
        )

    version, body_lines = sections[0]
    body = "\n".join(body_lines).strip()
    return version, body, ref_links.get(version)


def build_release_body(
    body: str,
    ref_link: str | None,
    include_downloads: bool,
) -> str:
    parts = [body]
    if include_downloads:
        parts.append(DOWNLOADS_NOTE)
    if ref_link and "/compare/" in ref_link:
        parts.append(f"**Full Changelog**: {ref_link}")
    return "\n\n".join(part for part in parts if part) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--changelog",
        type=Path,
        default=Path("CHANGELOG.md"),
        help="Path to CHANGELOG.md",
    )
    parser.add_argument(
        "--cargo-toml",
        type=Path,
        default=Path("Cargo.toml"),
        help="Path to workspace Cargo.toml",
    )
    parser.add_argument(
        "--version",
        default=None,
        help="Specific version or tag (e.g. 0.2.0 or v0.2.0). Defaults to latest in CHANGELOG.md.",
    )
    parser.add_argument(
        "--check-cargo",
        action="store_true",
        help="Verify that the extracted CHANGELOG.md version matches Cargo.toml [workspace.package].version.",
    )
    parser.add_argument(
        "--include-downloads",
        action="store_true",
        help="Append the draft-release Downloads note.",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=None,
        help="Write rendered release notes markdown to this file.",
    )
    parser.add_argument(
        "--github-output",
        type=Path,
        default=None,
        help="Append version, tag, and title to a GitHub Actions output file.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print extracted metadata as JSON to stdout.",
    )
    args = parser.parse_args()

    version, raw_body, ref_link = parse_changelog(args.changelog, args.version)
    if not raw_body:
        raise ValueError(f"Release section [{version}] in {args.changelog} is empty")

    if args.check_cargo:
        cargo_version = parse_cargo_workspace_version(args.cargo_toml)
        if cargo_version != version:
            print(
                f"Version mismatch: Cargo.toml has {cargo_version}, "
                f"but CHANGELOG.md has {version}.",
                file=sys.stderr,
            )
            return 1

    tag = f"v{version}"
    title = f"Soralus {tag}"
    body = build_release_body(raw_body, ref_link, args.include_downloads)

    if args.output is not None:
        args.output.write_text(body, encoding="utf-8")

    if args.github_output is not None:
        with args.github_output.open("a", encoding="utf-8") as fh:
            fh.write(f"version={version}\n")
            fh.write(f"tag={tag}\n")
            fh.write(f"title={title}\n")

    if args.json:
        print(
            json.dumps(
                {"version": version, "tag": tag, "title": title, "body": body},
                indent=2,
            )
        )
    else:
        print(f"Synced release metadata: {title} ({tag})")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())

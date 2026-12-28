#!/usr/bin/env bash
# Package Soralus (.app) and macOS DAW plugins (VST3, AU v2, CLAP)
# into a single .dmg containing a native multi-component macOS Installer (.pkg).
#
# Usage:
#   .github/packaging/build-macos-dmg.sh <tag> <artifact_os> [out_dir] [stage_dir]
# Example:
#   .github/packaging/build-macos-dmg.sh v0.2.0 macos-arm64 dist stage

set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "Usage: $0 <tag> <artifact_os> [out_dir] [stage_dir]" >&2
  exit 1
fi

TAG="$1"
ARTIFACT_OS="$2"
OUT_DIR="${3:-dist}"
STAGE_DIR="${4:-stage}"

VERSION="${TAG#v}"
PKG_VERSION="${VERSION%%-*}"

APP_BIN="${APP_BIN:-target/release/soralus}"
BUNDLES_DIR="${BUNDLES_DIR:-target/bundles}"
ICON_PATH="${ICON_PATH:-assets/soralus.icns}"
LICENSE_PATH="${LICENSE_PATH:-LICENSE}"

for required in "$APP_BIN" "$ICON_PATH" "$LICENSE_PATH"; do
  if [ ! -f "$required" ]; then
    echo "Missing required file: $required" >&2
    exit 1
  fi
done

case "$ARTIFACT_OS" in
  *arm64*) HOST_ARCH="arm64" ;;
  *x86_64*) HOST_ARCH="x86_64" ;;
  *) HOST_ARCH="arm64,x86_64" ;;
esac

rm -rf "$STAGE_DIR"
mkdir -p \
  "$OUT_DIR" \
  "$STAGE_DIR/app" \
  "$STAGE_DIR/vst3" \
  "$STAGE_DIR/au" \
  "$STAGE_DIR/clap" \
  "$STAGE_DIR/plists" \
  "$STAGE_DIR/scripts/au" \
  "$STAGE_DIR/pkgs" \
  "$STAGE_DIR/resources" \
  "$STAGE_DIR/dmg"

# 1. Assemble Soralus.app bundle
APP="$STAGE_DIR/app/Soralus.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$APP_BIN" "$APP/Contents/MacOS/Soralus"
chmod +x "$APP/Contents/MacOS/Soralus"
cp "$ICON_PATH" "$APP/Contents/Resources/soralus.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Soralus</string>
  <key>CFBundleDisplayName</key><string>Soralus</string>
  <key>CFBundleIdentifier</key><string>com.apraware.soralus</string>
  <key>CFBundleVersion</key><string>${PKG_VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>Soralus</string>
  <key>CFBundleIconFile</key><string>soralus.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Soralus requires audio input access for vocal playback and capture.</string>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "$APP"

# 2. Stage & ad-hoc sign DAW plugin bundles (VST3, AU v2, CLAP)
copy_and_sign_bundles() {
  local ext="$1"
  local dest="$2"
  local found=0
  shopt -s nullglob
  for bundle in "$BUNDLES_DIR"/*."$ext"; do
    cp -R "$bundle" "$dest/"
    local staged="$dest/$(basename "$bundle")"
    codesign --force --deep --sign - "$staged"
    found=1
  done
  shopt -u nullglob
  if [ "$found" -eq 0 ]; then
    echo "No *.$ext bundles found in $BUNDLES_DIR" >&2
    exit 1
  fi
}

copy_and_sign_bundles "vst3" "$STAGE_DIR/vst3"
copy_and_sign_bundles "component" "$STAGE_DIR/au"
copy_and_sign_bundles "clap" "$STAGE_DIR/clap"

chmod -R a+rX "$STAGE_DIR/app" "$STAGE_DIR/vst3" "$STAGE_DIR/au" "$STAGE_DIR/clap"

# 3. Build non-relocatable component .pkg installers
build_component_pkg() {
  local root_dir="$1"
  local identifier="$2"
  local install_location="$3"
  local out_pkg="$4"
  local plist_path="$5"
  local scripts_dir="${6:-}"

  pkgbuild --analyze --root "$root_dir" "$plist_path" >/dev/null
  python3 - "$plist_path" <<'PY'
import plistlib, sys
from pathlib import Path

path = Path(sys.argv[1])
with path.open("rb") as fh:
    entries = plistlib.load(fh)
for entry in entries:
    entry["BundleIsRelocatable"] = False
with path.open("wb") as fh:
    plistlib.dump(entries, fh)
PY

  local args=(
    --root "$root_dir"
    --component-plist "$plist_path"
    --identifier "$identifier"
    --version "$PKG_VERSION"
    --install-location "$install_location"
  )
  if [ -n "$scripts_dir" ]; then
    args+=(--scripts "$scripts_dir")
  fi
  pkgbuild "${args[@]}" "$out_pkg"
}

cat > "$STAGE_DIR/scripts/au/postinstall" <<'POSTINSTALL'
#!/bin/bash
# Refresh the macOS Audio Unit registry so DAWs detect the installed AU v2 plugin immediately.
killall -9 AudioComponentRegistrar 2>/dev/null || true
exit 0
POSTINSTALL
chmod +x "$STAGE_DIR/scripts/au/postinstall"

build_component_pkg \
  "$STAGE_DIR/app" \
  "com.apraware.soralus.app" \
  "/Applications" \
  "$STAGE_DIR/pkgs/soralus-app.pkg" \
  "$STAGE_DIR/plists/app.plist"

build_component_pkg \
  "$STAGE_DIR/vst3" \
  "com.apraware.soralus.vst3" \
  "/Library/Audio/Plug-Ins/VST3" \
  "$STAGE_DIR/pkgs/soralus-vst3.pkg" \
  "$STAGE_DIR/plists/vst3.plist"

build_component_pkg \
  "$STAGE_DIR/au" \
  "com.apraware.soralus.au" \
  "/Library/Audio/Plug-Ins/Components" \
  "$STAGE_DIR/pkgs/soralus-au.pkg" \
  "$STAGE_DIR/plists/au.plist" \
  "$STAGE_DIR/scripts/au"

build_component_pkg \
  "$STAGE_DIR/clap" \
  "com.apraware.soralus.clap" \
  "/Library/Audio/Plug-Ins/CLAP" \
  "$STAGE_DIR/pkgs/soralus-clap.pkg" \
  "$STAGE_DIR/plists/clap.plist"

# 4. Assemble unified product installer .pkg with selectable components
cp "$LICENSE_PATH" "$STAGE_DIR/resources/LICENSE.txt"

cat > "$STAGE_DIR/distribution.xml" <<DIST
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
  <title>Soralus ${TAG}</title>
  <organization>com.apraware.soralus</organization>
  <domains enable_localSystem="true" enable_currentUserHome="false" enable_anywhere="false"/>
  <options customize="always" require-scripts="false" hostArchitectures="${HOST_ARCH}"/>
  <license file="LICENSE.txt" mime-type="text/plain"/>

  <choices-outline>
    <line choice="choice.app"/>
    <line choice="choice.vst3"/>
    <line choice="choice.au"/>
    <line choice="choice.clap"/>
  </choices-outline>

  <choice id="choice.app"
          title="Soralus App"
          description="Soralus desktop vocal audio editor installed to /Applications/Soralus.app."
          start_selected="true">
    <pkg-ref id="com.apraware.soralus.app"/>
  </choice>

  <choice id="choice.vst3"
          title="VST3 Plugin"
          description="VST3 plugin with ARA 2 support installed to /Library/Audio/Plug-Ins/VST3."
          start_selected="true">
    <pkg-ref id="com.apraware.soralus.vst3"/>
  </choice>

  <choice id="choice.au"
          title="Audio Unit (AU v2) Plugin"
          description="Audio Unit v2 plugin with ARA 2 support installed to /Library/Audio/Plug-Ins/Components."
          start_selected="true">
    <pkg-ref id="com.apraware.soralus.au"/>
  </choice>

  <choice id="choice.clap"
          title="CLAP Plugin"
          description="CLAP plugin installed to /Library/Audio/Plug-Ins/CLAP."
          start_selected="true">
    <pkg-ref id="com.apraware.soralus.clap"/>
  </choice>

  <pkg-ref id="com.apraware.soralus.app" version="${PKG_VERSION}" onConclusion="none">soralus-app.pkg</pkg-ref>
  <pkg-ref id="com.apraware.soralus.vst3" version="${PKG_VERSION}" onConclusion="none">soralus-vst3.pkg</pkg-ref>
  <pkg-ref id="com.apraware.soralus.au" version="${PKG_VERSION}" onConclusion="none">soralus-au.pkg</pkg-ref>
  <pkg-ref id="com.apraware.soralus.clap" version="${PKG_VERSION}" onConclusion="none">soralus-clap.pkg</pkg-ref>
</installer-gui-script>
DIST

productbuild \
  --distribution "$STAGE_DIR/distribution.xml" \
  --package-path "$STAGE_DIR/pkgs" \
  --resources "$STAGE_DIR/resources" \
  "$STAGE_DIR/dmg/Install Soralus.pkg"

# 5. Package into compressed read-only .dmg (retry briefly on macOS CI 'Resource busy' flakes)
DMG_PATH="$OUT_DIR/soralus-${TAG}-${ARTIFACT_OS}.dmg"
rm -f "$DMG_PATH"

attempt=1
until hdiutil create \
  -volname "Soralus ${TAG}" \
  -srcfolder "$STAGE_DIR/dmg" \
  -ov \
  -format UDZO \
  -imagekey zlib-level=9 \
  "$DMG_PATH"; do
  if [ "$attempt" -ge 3 ]; then
    echo "hdiutil create failed after ${attempt} attempts" >&2
    exit 1
  fi
  echo "hdiutil create failed (attempt ${attempt}/3); retrying in 3s..." >&2
  rm -f "$DMG_PATH"
  sleep 3
  attempt=$((attempt + 1))
done

hdiutil verify "$DMG_PATH"
echo "Created macOS installer DMG: $DMG_PATH"

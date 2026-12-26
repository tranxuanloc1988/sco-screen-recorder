#!/bin/zsh
# Build SCO Screen Recorder.app (Intel) on the Mac.
# Usage: scripts/build-intel.sh [--debug]
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP="SCO Screen Recorder.app"
BINARY=SCORecorder
DIST="$ROOT/dist"
BUNDLE="$DIST/$APP"
IDENT="${SIGN_IDENTITY:--}"   # "-" = ad-hoc (dev); Developer ID for release

PROFILE=release
[[ "${1:-}" == "--debug" ]] && PROFILE=debug

export MACOSX_DEPLOYMENT_TARGET=12.3
export PATH="$HOME/.cargo/bin:$PATH"

# 1. Rust engine
FLAGS=(--target x86_64-apple-darwin --locked)
[[ "$PROFILE" == release ]] && FLAGS+=(--release)
cargo build --package sco-ffi "${FLAGS[@]}" --manifest-path "$ROOT/Cargo.toml"

# 2. Swift app (SPM)
cd "$ROOT/app/SCORecorder"
SWIFT_FLAGS=(--arch x86_64 -c "$PROFILE")
swift build "${SWIFT_FLAGS[@]}"

BIN_DIR=$(swift build "${SWIFT_FLAGS[@]}" --show-bin-path)
EXE="$BIN_DIR/$BINARY"
[[ -x "$EXE" ]] || { echo "error: swift binary missing at $EXE"; exit 1; }

# 3. Bundle
rm -rf "$BUNDLE"
mkdir -p "$BUNDLE/Contents/MacOS" "$BUNDLE/Contents/Resources"
cp "$EXE" "$BUNDLE/Contents/MacOS/$BINARY"
cp "$ROOT/app/SCORecorder/Sources/Info.plist" "$BUNDLE/Contents/Info.plist"
if [ -d "$ROOT/app/SCORecorder/Sources/Resources" ]; then
    cp -R "$ROOT/app/SCORecorder/Sources/Resources/"* "$BUNDLE/Contents/Resources/" 2>/dev/null || true
fi

# 4. Sign (ad-hoc for dev; sign.sh re-signs Developer ID for release)
codesign --sign "$IDENT" --force --timestamp=none "$BUNDLE"
codesign --verify --strict "$BUNDLE"
echo "== built: $BUNDLE"

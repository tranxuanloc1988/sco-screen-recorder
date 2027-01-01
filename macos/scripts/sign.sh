#!/bin/zsh
# Developer ID sign — reuses the SCO signing identity already on this Mac.
# Usage: scripts/sign.sh [path-to.app]
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP="${1:-$ROOT/dist/SCO Screen Recorder.app}"
IDENT="Developer ID Application: SCO VIETNAM COMPANY LIMITED (3XV4RW8S36)"
ENT="$ROOT/entitlements/SCORecorder.entitlements"

find "$APP" -depth \( -name "*.framework" -o -name "*.bundle" -o -name "*.dylib" -o -name "*.appex" -o -name "*.xpc" \) | while read -r i; do
  codesign -s "$IDENT" --options runtime --timestamp --force "$i"
done
codesign -s "$IDENT" --options runtime --timestamp --force --entitlements "$ENT" "$APP"
codesign -vvv --deep --strict "$APP"
echo "== signed: $APP"

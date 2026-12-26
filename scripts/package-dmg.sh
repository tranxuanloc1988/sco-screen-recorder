#!/bin/zsh
# DMG package + notarize — run AFTER sign.sh.
# Usage: scripts/package-dmg.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP="$ROOT/dist/SCO Screen Recorder.app"
DMG="$ROOT/dist/SCO-Screen-Recorder-Intel.dmg"

rm -f "$DMG"
hdiutil create -volname "SCO Screen Recorder" -srcfolder "$APP" -ov -format UDZO "$DMG"
"$ROOT/scripts/notarize.sh" "$DMG"
xcrun stapler validate "$DMG"
echo "== dmg: $DMG"

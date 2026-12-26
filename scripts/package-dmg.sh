#!/bin/zsh
# DMG package + notarize — run AFTER sign.sh.
# Usage: scripts/package-dmg.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP="$ROOT/dist/SCO Screen Recorder.app"
DMG="$ROOT/dist/SCO-Screen-Recorder-Intel.dmg"

rm -f "$DMG"
# NOTE: volume name must differ from the .app bundle name —
# this box refuses mkdir of "<Vol>/<Vol>.app" (EPERM, Hackintosh
# quirk). Mount writable image, copy with cp -X (xattrs denied on
# mounted volumes), then convert to UDZO.
VOL="SCO Recorder"
W=/tmp/sco-dmg-work.dmg
rm -f "$W"
hdiutil create -size 300m -fs HFS+J -volname "$VOL" -attach "$W"
cp -RX "$APP" "/Volumes/$VOL/"
ln -sfn /Applications "/Volumes/$VOL/Applications"
hdiutil detach "/Volumes/$VOL"
hdiutil convert "$W" -format UDZO -o "$DMG"
rm -f "$W"
"$ROOT/scripts/notarize.sh" "$DMG"
xcrun stapler validate "$DMG"
echo "== dmg: $DMG"

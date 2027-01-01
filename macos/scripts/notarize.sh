#!/bin/zsh
# Notarize + staple — same App Store Connect key as the SCO HOS pipeline.
# Usage: scripts/notarize.sh [path-to.app-or-dmg]
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGET="${1:-$ROOT/dist/SCO Screen Recorder.app}"
# Absolute path — the ditto step below cd's into TARGET's dir.
TARGET="$(cd "$(dirname "$TARGET")" && pwd)/$(basename "$TARGET")"
KEY=~/scohos/AuthKey_956BW695HX.p8
KEYID=956BW695HX
ISSUER=88e08ee5-ba3e-4e2f-a117-89d7a5d3c801

WORK=$(mktemp -d /tmp/sconotary.XXXXXX)
case "$TARGET" in
  *.dmg) SUBMIT="$TARGET" ;;
  *) cd "$(dirname "$TARGET")" && ditto -c -k --keepParent "$(basename "$TARGET")" "$WORK/submit.zip" && SUBMIT="$WORK/submit.zip" ;;
esac

xcrun notarytool submit "$SUBMIT" --key "$KEY" --key-id "$KEYID" --issuer "$ISSUER" --wait
xcrun stapler staple "$TARGET"
echo "== notarized+stapled: $TARGET"

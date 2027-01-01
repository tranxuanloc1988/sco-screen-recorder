# -*- coding: utf-8 -*-
"""Regenerate crates/sco-gui/assets/sco.ico from the V2 logo PNG.

The committed sco.ico is the app icon resource embedded into
recorder-gui.exe (taskbar / alt-tab / taskmgr / shortcut / tray source
image). This script exists so the asset is reproducible — it is NOT run
at build time (no build-time Python dependency).

Usage (Windows, from repo root):
    python scripts/make-ico.py

Requires Pillow for resampling. Produces a multi-size RGBA ICO
(16/20/24/32/40/48/64/128/256). Frames >= a threshold are stored as
PNG inside the .ico container (legal since Windows Vista) — small
sizes are stored as PNG too; Pillow writes PNG frames by default.
"""

from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "crates" / "sco-gui" / "assets" / "128x128@2x.png"  # 256x256 RGBA
DST = ROOT / "crates" / "sco-gui" / "assets" / "sco.ico"
SIZES = [(d, d) for d in (16, 20, 24, 32, 40, 48, 64, 128, 256)]


def main() -> None:
    im = Image.open(SRC).convert("RGBA")
    if im.size != (256, 256):
        im = im.resize((256, 256), Image.Resampling.LANCZOS)
    im.save(DST, format="ICO", sizes=SIZES)
    print(f"wrote {DST} ({DST.stat().st_size} bytes)")


if __name__ == "__main__":
    main()

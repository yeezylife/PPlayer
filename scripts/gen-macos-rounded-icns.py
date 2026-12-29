#!/usr/bin/env python3
"""Generate a macOS-style rounded (squircle) .icns from the source artwork.

macOS shows a third-party app's `.icns` content verbatim — it applies no
rounding of its own. This script bakes the macOS "squircle" (a superellipse,
not a plain rounded rectangle) plus the standard ~10% transparent margin into
`icon-macos-rounded.icns` (and `icon.icns`), used by both macOS arm64 and amd64
builds so they match Apple's icon grid.

Usage:
    python3 scripts/gen-macos-rounded-icns.py

Output:
    etlp-gui/src-tauri/icons/icon-macos-rounded.icns
    etlp-gui/src-tauri/icons/icon.icns
"""

from __future__ import annotations

import io
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
from PIL import Image

# Apple's macOS icon grid (1024 px canvas): the rounded body is 824×824,
# centred, leaving a 100 px margin for the system drop shadow. The corner is a
# squircle approximated by a superellipse |x|^N + |y|^N ≤ 1 with N ≈ 5.
CANVAS = 1024
BODY = 824
MARGIN = (CANVAS - BODY) // 2
SUPERELLIPSE_N = 5.0
SUPERSAMPLE = 4  # render the mask at 4× then downsample for smooth edges

# iconutil .iconset members: (filename, pixel size).
ICONSET = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def squircle_mask(size: int) -> Image.Image:
    """Return an L-mode superellipse mask of the given square size."""
    coords = np.arange(size)
    axis = (size - 1) / 2.0
    norm = (coords - axis) / axis
    nx = np.abs(norm)[np.newaxis, :] ** SUPERELLIPSE_N
    ny = np.abs(norm)[:, np.newaxis] ** SUPERELLIPSE_N
    inside = (nx + ny) <= 1.0
    return Image.fromarray((inside * 255).astype(np.uint8))


def build_master(source: Path) -> Image.Image:
    """Return the 1024×1024 squircle-masked, margin-padded master image."""
    hi = BODY * SUPERSAMPLE
    art = Image.open(source).convert("RGBA").resize((hi, hi), Image.LANCZOS)
    mask = squircle_mask(hi)
    # Intersect the artwork's own alpha with the squircle so transparent source
    # pixels stay transparent.
    alpha = Image.composite(art.getchannel("A"), Image.new("L", (hi, hi), 0), mask)
    art.putalpha(alpha)

    body = art.resize((BODY, BODY), Image.LANCZOS)
    canvas = Image.new("RGBA", (CANVAS, CANVAS), (0, 0, 0, 0))
    canvas.paste(body, (MARGIN, MARGIN), body)
    return canvas


def write_icns_portable(master: Image.Image, out_path: Path) -> None:
    """Write a standard PNG-chunk .icns file without requiring macOS iconutil."""
    chunks_spec = [
        (b"icp4", 16),
        (b"icp5", 32),
        (b"icp6", 64),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
        (b"ic10", 1024),
        (b"ic11", 32),
        (b"ic12", 64),
        (b"ic13", 256),
        (b"ic14", 512),
    ]
    png_cache: dict[int, bytes] = {}
    body_bytes = bytearray()
    for tag, size in chunks_spec:
        if size not in png_cache:
            bio = io.BytesIO()
            master.resize((size, size), Image.LANCZOS).save(bio, format="PNG")
            png_cache[size] = bio.getvalue()
        data = png_cache[size]
        body_bytes += tag + struct.pack(">I", len(data) + 8) + data
    total_len = 8 + len(body_bytes)
    with open(out_path, "wb") as fp:
        fp.write(b"icns" + struct.pack(">I", total_len) + body_bytes)


def main() -> int:
    root = repo_root()
    icons = root / "etlp-gui" / "src-tauri" / "icons"
    source = icons / "source.png"
    if not source.exists():
        print(f"error: source artwork not found: {source}", file=sys.stderr)
        return 1

    master = build_master(source)
    out = icons / "icon-macos-rounded.icns"
    out_default = icons / "icon.icns"

    if shutil.which("iconutil"):
        with tempfile.TemporaryDirectory() as tmp:
            iconset = Path(tmp) / "icon.iconset"
            iconset.mkdir()
            for name, size in ICONSET:
                master.resize((size, size), Image.LANCZOS).save(iconset / name)
            subprocess.run(
                ["iconutil", "-c", "icns", str(iconset), "-o", str(out)],
                check=True,
            )
        shutil.copy2(out, out_default)
    else:
        write_icns_portable(master, out)
        shutil.copy2(out, out_default)

    print(f"wrote {out}")
    print(f"wrote {out_default}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

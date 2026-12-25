"""Says how large pictures of the screen are, and which part of the window's page is not in its most
common colour. An empty page has next to nothing in others.

    python3 colours.py PICTURE...
"""

import collections
import os
import struct
import subprocess
import sys
import tempfile


def read(path):
    """The rows of the picture, as bytes of three or four for each pixel."""
    with tempfile.TemporaryDirectory() as folder:
        bitmap = os.path.join(folder, "picture.bmp")
        subprocess.run(["sips", "-s", "format", "bmp", path, "--out", bitmap], check=True, capture_output=True)
        with open(bitmap, "rb") as file:
            data = file.read()
    start = struct.unpack_from("<I", data, 10)[0]
    width, height = struct.unpack_from("<ii", data, 18)
    size = struct.unpack_from("<H", data, 28)[0] // 8
    row = (width * size + 3) // 4 * 4
    rows = [data[start + row * y : start + row * y + width * size] for y in range(abs(height))]
    return width, rows if height < 0 else rows[::-1], size


for path in sys.argv[1:]:
    width, rows, size = read(path)
    height = len(rows)
    # The middle, without the menu bar, the tabs and the Dock.
    counts = collections.Counter(
        row[x * size : x * size + 3]
        for row in rows[height // 4 : height * 3 // 4 : 4]
        for x in range(width // 4, width * 3 // 4, 4)
    )
    total = sum(counts.values())
    part = 100 - 100 * counts.most_common(1)[0][1] / total
    name = os.path.splitext(os.path.basename(path))[0]
    print(f"{name}: {width}x{height}, {part:.0f} % not in the main colour, {len(counts)} colours")

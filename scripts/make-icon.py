"""Draws crates/cli/icon.ico: two screens that share one picture.

Needs only the standard library. Run it from the project folder.
"""
import struct
import zlib

SAMPLES = 4


def rounded(x, y, left, top, right, bottom, r):
    """Whether a point is in a rectangle with round corners."""
    cx, cy = min(max(x, left + r), right - r), min(max(y, top + r), bottom - r)
    inside = left <= x <= right and top <= y <= bottom
    return inside and (x - cx) ** 2 + (y - cy) ** 2 <= r * r


def color(x, y):
    """Color of a point; both coordinates go from 0 to 1."""
    if not rounded(x, y, 0.02, 0.02, 0.98, 0.98, 0.23):
        return None
    t = (x + y) / 2
    back = tuple(a + (b - a) * t for a, b in zip((16, 134, 126), (7, 74, 84)))
    if rounded(x, y, 0.42, 0.42, 0.84, 0.76, 0.06):
        return (255, 255, 255)
    if rounded(x, y, 0.37, 0.37, 0.89, 0.81, 0.10):
        return back
    if rounded(x, y, 0.16, 0.22, 0.60, 0.58, 0.06):
        return (143, 227, 212)
    return back


def png(size):
    rows = []
    for py in range(size):
        row = bytearray([0])
        for px in range(size):
            found = []
            for i in range(SAMPLES * SAMPLES):
                dx, dy = (i % SAMPLES + 0.5) / SAMPLES, (i // SAMPLES + 0.5) / SAMPLES
                c = color((px + dx) / size, (py + dy) / size)
                if c:
                    found.append(c)
            n = max(len(found), 1)
            row += bytes(round(sum(c[k] for c in found) / n) for k in range(3))
            row.append(round(255 * len(found) / SAMPLES**2))
        rows.append(bytes(row))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    head = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(b"".join(rows), 9)) + chunk(b"IEND", b"")


sizes = [16, 20, 24, 32, 40, 48, 64, 256]
images = [png(s) for s in sizes]
offset = 6 + 16 * len(sizes)
with open("crates/cli/icon.ico", "wb") as f:
    f.write(struct.pack("<HHH", 0, 1, len(sizes)))
    for s, data in zip(sizes, images):
        f.write(struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), offset))
        offset += len(data)
    for data in images:
        f.write(data)

"""Copy E.3 and independently verify digits from rendered table cells."""
from pathlib import Path
import re
import subprocess
import numpy as np

PDF = "ts_102366v010401p.pdf"


def spans(mask):
    borders = np.flatnonzero(np.diff(np.r_[False, mask, False]))
    return list(zip(borders[::2], borders[1::2]))


def cells(page):
    # Binary PGM. Find adjacent horizontal rules one data row apart,
    # then vertical rules within each row.
    buf = subprocess.check_output(["pdftoppm", "-gray", "-r", "360", "-singlefile",
                                  "-f", str(page), "-l", str(page), PDF],
                                  stderr=subprocess.DEVNULL)
    magic, size, limit, pixels = buf.split(b"\n", 3)
    assert magic == b"P5" and limit == b"255"
    width, height = map(int, size.split())
    ink = np.frombuffer(pixels, dtype=np.uint8).reshape(height, width) < 170
    lines = spans(ink.sum(axis=1) > width*.70)
    for (_, y), (z, _) in zip(lines, lines[1:]):
        if not 45 <= z-y <= 58 or (page == 175 and y < height*.65):
            continue
        row = ink[y+2:z-2]
        cols = spans(row.all(axis=0))
        if len(cols) != 8:
            continue
        yield [row[:, a+2:b-2] for (_, a), (b, _) in zip(cols, cols[1:])]


def shapes(cell, word):
    advances = [12.5 if d == 'f' else 22.5 if d in 'cx' else 25 for d in word]
    left = np.flatnonzero(cell.any(axis=0))[0] - (5 if word[0]=='1' else 2)
    cuts = [0] + [round(left+x) for x in np.cumsum(advances)[:-1]] + [cell.shape[1]]
    for a, b in zip(cuts, cuts[1:]):
        g = cell[:, a:b]
        ranges = spans(g.any(axis=0))
        l, r = max(ranges, key=lambda u: u[1]-u[0])
        g = g[:, l:r]
        g = g[g.any(axis=1)]
        h, w = g.shape
        # Keep aspect ratios and glyph sizes, center in a common box.
        tile = np.zeros((40, 30), dtype=bool)
        i, j = 36-h, (30-w)//2
        tile[i:i+h, j:j+w] = g
        yield tile


def main():
    txt = subprocess.check_output(["pdftotext", "-layout", "-f", "175", "-l", "191",
                                   PDF, "-"]).decode("utf8")
    h = 0
    rows = []
    samples = {}
    for page, text in enumerate(txt.split("\f")[:17], 175):
        printed = list(cells(page))
        lines = [line.split() for line in text.splitlines() if "0x" in line]
        assert len(printed) == len(lines), (page, len(printed), len(lines))
        for line, row in zip(lines, printed):
            if line[0] == "0":
                h += 1
                count = 0
            assert int(line[0]) == count and len(line) == 7
            assert all(re.fullmatch("0x[0-9a-f]{4}", x) for x in line[1:])
            for col, (word, cell) in enumerate(zip(line, row)):
                glyphs = list(shapes(cell, word))
                assert len(word) == len(glyphs), (page, count, col, word, len(glyphs))
                for digit, tile in zip(word, glyphs):
                    samples.setdefault(digit, []).append((tile, page, count, col, word))
            rows.append(" ".join([str(h), str(count)] + [x[2:] for x in line[1:]]))
            count += 1
    assert h == 7 and len(rows) == 956
    # Reference glyphs come from the first rendered and visually checked pages.
    alphabet = sorted(samples)
    prototypes = np.stack([np.mean([s[0] for s in samples[c] if s[1] <= 177], axis=0)
                           for c in alphabet]) >= .5
    errors = []
    for c, entries in samples.items():
        for tile, *where in entries:
            d = np.count_nonzero(tile != prototypes, axis=(1, 2))
            if alphabet[d.argmin()] != c:
                errors.append((where, c, alphabet[d.argmin()]))
    assert not errors, (len(errors), errors[:10])
    print(len(rows), "vectors,", sum(map(len, samples.values())), "glyphs checked")
    Path("vq.txt").write_text("\n".join(rows)+"\n", encoding="ascii", newline="\n")


if __name__ == "__main__":
    main()

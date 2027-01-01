"""Compare only the numerical tables. A/52 never supplies reference values."""
from fractions import Fraction as F
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
import aht


def pages():
    data = subprocess.check_output(["pdftotext", "-layout", "-f", "161", "-l", "257",
                                    str(ROOT / "A52-2018.pdf"), "-"])
    return dict(enumerate(data.decode("utf8").split("\f"), 161))


def comparison(p):
    for key, n in re.findall(r"‘([01]{2})’\s+(\d+) blocks? per syncframe", p[161]):
        i = int(key, 2)
        yield "E.1.3", i, [aht.BLOCKS[i]], [int(n)]
    strategies = {"R": 0, "D15": 1, "D25": 2, "D45": 3}
    for line in p[174].splitlines():
        w = line.split()
        if len(w) == 7 and w[0].isdigit() and w[1] in strategies:
            i = int(w[0])
            yield "E.1.9", i, aht.prior.frame_strategy(i), [strategies[k] for k in w[1:]]
    for line in p[196].splitlines():
        w = line.split()
        if len(w) == 4 and all(k.isdigit() for k in w):
            for i, v in (w[:2], w[2:]):
                yield "E.2.1", int(i), [aht.HEBAPTAB[int(i)]], [int(v)]
    for line in p[197].splitlines():
        w = line.replace(",", "").split()
        if len(w) >= 4 and w[0].isdigit():
            h = int(w[0])
            kind = "N/A" if not h else "VQ" if h < 8 else "symmetric + GAQ"
            levels = None if w[-2] == "N/A" else int(w[-2])
            width = list(map(int, w[-1].strip("()").split("/")))
            yield ("E.2.2", h, [kind, aht.LEVELS[h], aht.WIDTH[h]]+([6] if 1 <= h <= 7 else []),
                   [" ".join(w[1:-2]), levels]+width)
    modes = p[200].split("Table E3.3 Gain")[1].split("For the case")[0]
    for i, row in enumerate(re.split(r"(?m)^\s*0x", modes)[1:]):
        vals = re.findall(r"\d+(?:\.\d+)?", row)
        if i == 3:  # last gain wraps to next line beneath the range
            vals.insert(4, vals.pop())
        left = [i] if not i else [i, "1.67" if i == 3 else "1", *aht.GAINS[i],
                                  8, aht.LIMIT[i]-1]
        yield "E.2.3", i, list(map(str, left)), vals
    for gain, index in re.findall(r"(?m)^\s*(\d+)\s+(\d+)\s*$", p[200].split("Mapped Value")[1]):
        yield "E.2.4", int(index), [aht.GAINS[3][int(index)]], [int(gain)]

    # Superscripts transcribed from the rendered tables (ETSI p.156,
    # A/52 printed p.183). Layout extraction alone loses the distinction.
    assert "2/(2m" in p[201]
    for m in aht.WIDTH[8:]:
        q = 2**m
        left = [m, m-1, m-1, m-2, m, q-1, q//2-1, q//2, q//4-1, q,
                F(2, q-1), F(2, q), F(2, q-2), F(2, q), F(3, 2*q-2)]
        right = [m, m-1, m-1, m-2, m, 2**m-1, 2**(m-1)-1, 2**(m-1), 2**(m-2)-1, 2**m,
                 F(2, 2*m-1), F(1, 2**(m-1)), F(1, 2**(m-1)-1), F(1, 2**(m-1)), F(3, 2**(m+1)-2)]
        yield "E.2.5", m, left, right
    for line in p[202].splitlines():
        if "0x" in line:
            vals = line.split()
            if vals[0].isdigit():
                h = int(vals.pop(0))
            sign = vals.pop(0)
            assert sign in ("x≥0", "x<0")
            got = [None if v == "N/A" else int(v, 16) for v in vals]
            yield "E.2.6", (h, sign), aht.REMAP[2*(h-8)+int(sign=="x<0")], got
    for page in range(234, 258):
        for line in p[page].splitlines():
            if "VQ Table for hebap" in line:
                h = int(line.split("for hebap ")[1][0])
            elif "0x" in line:
                idx, *words = line.split()
                i = int(idx)
                yield f"E.3.{h}", i, aht.VQ[h][i], [int(x, 16) for x in words]


def main():
    expected = dict(zip(("E.1.3", "E.1.9", "E.2.1", "E.2.2", "E.2.3", "E.2.4", "E.2.5", "E.2.6"),
                        (4, 32, 64, 20, 4, 3, 12, 24)))
    expected.update({f"E.3.{i}": len(v) for i, v in aht.VQ.items()})
    rows = {table: set() for table in expected}
    counts = dict.fromkeys(expected, 0)
    diffs = []
    for table, i, left, right in comparison(pages()):
        assert i not in rows[table] and len(left) == len(right), (table, i, left, right)
        rows[table].add(i)
        counts[table] += len(left)
        for j, (a, b) in enumerate(zip(left, right)):
            if a != b:
                diffs.append(f"| {table} | {i} | {j} | {a} | {b} |")
    report = ["# Numerical comparison with A/52:2018", "",
              "Table numbers below follow TS 102 366 V1.4.1. Rows are matched by key.",
              "Counts exclude row keys and include quantizer labels and N/A cells.",
              "The frame strategy mapping comes from the supplied earlier reference.",
              "All 5,736 VQ words are compared as unsigned hex patterns before scaling.", "",
              "| Table | Rows | Cells |", "|---|---:|---:|"]
    for t, n in expected.items():
        assert len(rows[t]) == n, (t, len(rows[t]), n)
        report.append(f"| {t} | {n} | {counts[t]} |")
    report.extend(["", "## Differences", "",
        "For E.2.5 each row is one value of m from E.2.2. The columns are the five",
        "widths, five level counts and five steps in printed order, numbered from zero.",
        "Column 10 is the G = 1 step. ETSI p. 156 prints 2/(2^m − 1). A/52 p. 183",
        "prints 2/(2m − 1) with a baseline m. The entries below take that typography",
        "literally. The two formulas were checked on rendered pages. The implementation",
        "uses ETSI only. Other rows are extracted from the comparison PDF at run time.", "",
        "| Table | Row | Column | ETSI | A/52 |", "|---|---|---:|---:|---:|", *diffs])
    (ROOT / "TABLES.md").write_text("\n".join(report)+"\n", encoding="utf8", newline="\n")
    print(sum(counts.values()), "cells,", len(diffs), "differences")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""The first frame of a JOC stream in the QMF domain: does Dolby's decode
follow the `OwnMatrix` candidate (round 7, M7.1)?

ETSI TS 103 420 has the first frame of a stream interpolate from a previous
matrix of zero, so oadec's objects rise over the 24 QMF slots of frame 0; the
Dolby decoder may hold the frame's own matrix from the first slot (H-A1). The
candidate that does so is oadec's `FirstFrame::OwnMatrix` (P4, `joc_tap`).

The rule of ONAY 1 (it replaces the sharp `24 / (ts + 1)` slot curve of the
plan, which a decode does not show once it has been through a synthesis and an
analysis bank, since those spread a slot over its neighbours): all three
decodes, Dolby's, oadec's default and the candidate's, go through the same
analysis (`tools/joc_qmf_reference.py`), and the measured ratio
`R = Z_dolby / Z_oadec` is compared with the candidate's simulated ratio
`R_sim = Z_candidate / Z_oadec`, that is `Q = Z_dolby / Z_candidate` is
judged. H-A1 is `supported` when, over the cells that carry signal on every
side, `Im Q / |Q| <= 1e-3`, the spread of `Q` over subbands and over objects is
at most 0.5 %, and in every measured slot (a slot with at least one cell left
after the floor) the median of `Q` is within 1 % of 1. A slot without a cell
is not judged: the verdict is over the measured cells, and the output says how
many those are (round 7 fix 4). Through the synthesis and analysis bank, slots
0-1 (on some inputs 2) of frame 0 have no cell above the default floor on any
of M7.1's inputs, nor on the bank known answer below, so those slots are never
judged. H-A2
(a ratio that depends on the subband and not on the object) is read on the
measured `R` as the plan wrote it: spread over subbands >= 10 %, over objects
<= 0.5 %. The limits are recorded in the output.

    python tools/joc_start_ratio.py --dolby D.npy --oadec O.npy --candidate C.npy --out ratio.json
    python tools/joc_start_ratio.py --self-test [--tables <ETSI ts_103420_tables.c or zip>]

Inputs: complex arrays `[ts][sb][obj]` of frame 0 (24 slots) from the same
analysis; `.npy` needs numpy, `.json` holds `{"re": [...], "im": [...]}`.
Without `--candidate` only a description is written (no H-A1 verdict). A cell
more than `--floor-db` below the frame's largest on any side is left out; the
coverage left is recorded for each ratio: cells measured of all, the slots
without a cell, and the subbands and objects measured. A verdict of one cell
is possible and shows there.

The self-test has two parts. Three known answers on the ratio itself (a
candidate that equals Dolby, one off by a constant, one off by subband) need
nothing. Two known answers through the bank (`joc_qmf_reference.analysis` and
`synthesis`) need numpy: a Dolby decode that is the candidate's gives
`supported`, one that is oadec's default gives `unresolved`, and the sharp
slot curve, applied to the first, misses by more than 1 %, which is why it is
no longer the rule. The bank's prototype window is the one of the ETSI table
file when `--tables` (or `OADEC_ETSI_TABLES`) names it, else a sine window: the
known answers depend on every side passing the same bank, not on its window.

Verdicts: `supported` for a hypothesis whose every condition holds, otherwise
`unresolved` (a hypothesis is never `rejected` by this script alone).

Exit codes: 0 analysed (whatever the verdict), 1 a self-test failed, 2 bad input.
"""
from __future__ import annotations

import argparse
import cmath
import json
import os
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SLOTS = 24
# Plan section 7, M7.1, as ONAY 1 corrected it, written before any measurement.
LIMITS = {
    "imag_over_abs_max": 1e-3,      # H-A1: Im Q / |Q| <= 1e-3
    "spread_max": 0.005,            # H-A1: spread of Q over subbands and over objects <= 0.5 %
    "slot_error_max": 0.01,         # H-A1: per slot, |median Q - 1| <= 1 %
    "band_spread_min": 0.10,        # H-A2: spread of R over subbands >= 10 %
    "object_spread_max": 0.005,     # H-A2: spread of R over objects <= 0.5 %
}
# Descriptive only (the plan's first rule, no longer a criterion)
MODELS = {
    "24/(ts+1)": lambda ts: SLOTS / (ts + 1),
    "24/(ts+2)": lambda ts: SLOTS / (ts + 2),
}


def spread(values: list[float]) -> float:
    """(max - min) / |median|, the relative width of a set of ratios."""
    if len(values) < 2:
        return 0.0
    med = statistics.median(values)
    return (max(values) - min(values)) / abs(med) if med else float("inf")


def _cells(num, den, others, floor_db: float):
    """(ts, sb, obj, num/den) where every side is above the floor."""
    sides = [num, den, *others]
    peak = max(abs(z) for side in sides for slot in side for band in slot for z in band)
    if peak == 0:
        raise ValueError("no side carries signal")
    floor = peak * 10 ** (-floor_db / 20)
    out = []
    for ts in range(len(den)):
        for sb in range(len(den[ts])):
            for obj in range(len(den[ts][sb])):
                vals = [side[ts][sb][obj] for side in sides]
                if all(abs(v) > floor for v in vals):
                    out.append((ts, sb, obj, vals[0] / vals[1]))
    if not out:
        raise ValueError("no cell carries signal on every side")
    return out


def _shape(cells, nts: int) -> dict:
    imag = max(abs(r.imag) / abs(r) for *_, r in cells)
    medians, band_spread, obj_spread = [], 0.0, 0.0
    for ts in range(nts):
        here = [(sb, obj, r.real) for t, sb, obj, r in cells if t == ts]
        if not here:
            medians.append(None)
            continue
        medians.append(statistics.median(v for *_, v in here))
        by_band: dict[int, list[float]] = {}
        by_obj: dict[int, list[float]] = {}
        for sb, obj, v in here:
            by_band.setdefault(sb, []).append(v)
            by_obj.setdefault(obj, []).append(v)
        band_spread = max(band_spread, spread([statistics.median(v) for v in by_band.values()]))
        obj_spread = max(obj_spread, spread([statistics.median(v) for v in by_obj.values()]))
    return {"imag_over_abs_max": imag, "band_spread": band_spread, "object_spread": obj_spread,
            "slot_medians": medians}


def coverage(cells, grid) -> dict:
    """What the floor left of a [ts][sb][obj] grid: cells measured of all, the
    slots without a cell, the subbands and objects that have one."""
    nts = len(grid)
    total = sum(len(band) for slot in grid for band in slot)
    slots = {c[0] for c in cells}
    return {"cells": len(cells), "cells_total": total, "slots": len(slots), "of_slots": nts,
            "slots_without_cells": [s for s in range(nts) if s not in slots],
            "bands": len({c[1] for c in cells}), "objects": len({c[2] for c in cells})}


def scope(cov: dict) -> str:
    return (f"over measured cells: {cov['cells']}/{cov['cells_total']} cells, {cov['slots']}/{cov['of_slots']} slots "
            f"(without a cell: {cov['slots_without_cells'] or 'none'}), {cov['bands']} subbands, "
            f"{cov['objects']} objects")


def analyse(dolby, ours, candidate=None, floor_db: float = 60.0, limits: dict | None = None) -> dict:
    """`dolby`, `ours`, `candidate`: nested sequences [ts][sb][obj] of complex numbers."""
    lim = {**LIMITS, **(limits or {})}
    nts = len(ours)
    if nts == 0 or nts != len(dolby) or (candidate is not None and len(candidate) != nts):
        raise ValueError("the arrays differ in slots or are empty")
    others = [candidate] if candidate is not None else []
    rc = _cells(dolby, ours, others, floor_db)
    r = _shape(rc, nts)
    curve_error = {name: max(abs(c / model(ts) - 1) for ts, c in enumerate(r["slot_medians"]) if c is not None)
                   for name, model in MODELS.items()}
    h_a2 = r["band_spread"] >= lim["band_spread_min"] and r["object_spread"] <= lim["object_spread_max"]
    out = {
        "floor_db": floor_db,
        "limits": lim,
        "measured_ratio": r,
        "sharp_curve_error_descriptive": curve_error,
        "verdicts": {"H-A2": "supported" if h_a2 else "unresolved"},
        "coverage": {"H-A2": coverage(rc, ours)},
    }
    out["verdict_scope"] = {"H-A2": scope(out["coverage"]["H-A2"])}
    if candidate is None:
        out["verdicts"]["H-A1"] = None
        out["note"] = "no candidate given: H-A1 is judged against the candidate's simulated ratio only"
        return out
    qc = _cells(dolby, candidate, [ours], floor_db)
    q = _shape(qc, nts)
    slot_error = max(abs(m - 1) for m in q["slot_medians"] if m is not None)
    h_a1 = (q["imag_over_abs_max"] <= lim["imag_over_abs_max"] and q["band_spread"] <= lim["spread_max"]
            and q["object_spread"] <= lim["spread_max"] and slot_error <= lim["slot_error_max"])
    out["coverage"]["H-A1"] = coverage(qc, ours)
    out["verdict_scope"]["H-A1"] = scope(out["coverage"]["H-A1"])
    out.update(cells_used=len(qc), dolby_over_candidate=q, slot_error=slot_error)
    out["verdicts"]["H-A1"] = "supported" if h_a1 else "unresolved"
    return out


def load(path: Path):
    if path.suffix == ".npy":
        import numpy as np  # noqa: PLC0415
        return np.load(path).tolist()
    doc = json.loads(path.read_text(encoding="utf-8"))
    re_, im_ = doc["re"], doc["im"]
    return [[[complex(a, b) for a, b in zip(ra, ia)] for ra, ia in zip(rs, is_)] for rs, is_ in zip(re_, im_)]


# ---- self-test ---------------------------------------------------------------------

def _field(ratio, nsb: int = 8, nobj: int = 4, seed: int = 12345):
    """A fixed pseudo-random field `[ts][sb][obj]` and the same times ratio(ts, sb, obj)."""
    base, scaled = [], []
    for ts in range(SLOTS):
        sb_b, sb_s = [], []
        for sb in range(nsb):
            o_b, o_s = [], []
            for obj in range(nobj):
                seed = (seed * 1103515245 + 12345) % (1 << 31)
                z = cmath.rect(0.1 + seed / (1 << 31), 2 * cmath.pi * (seed % 997) / 997)
                o_b.append(z)
                o_s.append(z * ratio(ts, sb, obj))
            sb_b.append(o_b)
            sb_s.append(o_s)
        base.append(sb_b)
        scaled.append(sb_s)
    return base, scaled


def ratio_known_answers() -> list[str]:
    """Three known answers on the ratio itself, Dolby against the candidate."""
    ramp = lambda ts, sb, obj: SLOTS / (ts + 1)  # noqa: E731
    ours, cand = _field(lambda ts, sb, obj: 1.0)
    _, cand = _field(ramp)  # the candidate holds what oadec ramps
    failures = []
    cases = [
        ("dolby = candidate", lambda ts, sb, obj: ramp(ts, sb, obj), {"H-A1": "supported", "H-A2": "unresolved"}),
        ("dolby = candidate x 1.7", lambda ts, sb, obj: 1.7 * ramp(ts, sb, obj),
         {"H-A1": "unresolved", "H-A2": "unresolved"}),
        ("dolby by subband", lambda ts, sb, obj: (1.0 + 0.1 * sb) * ramp(ts, sb, obj),
         {"H-A1": "unresolved", "H-A2": "supported"}),
    ]
    for name, ratio, want in cases:
        _, dolby = _field(ratio)
        got = analyse(dolby, ours, cand)
        if got["verdicts"] != want:
            failures.append(f"{name}: {got['verdicts']}, {want} expected")
        else:
            print(f"ok   joc_start_ratio {name}: {got['verdicts']}")
    failures += coverage_known_answer(ours, cand, ramp)
    return failures


def coverage_known_answer(ours, cand, ramp) -> list[str]:
    """Dolby equals the candidate, but only slot 23 carries signal above the
    floor. The class stays what the rule gives over the measured cells
    (`supported`), and the coverage shows how little that is: 32 of 768 cells,
    slots 0-22 without a cell (round 7 fix 4, lead decision C: the rule is not
    changed after the results, the coverage is reported)."""
    _, dolby = _field(ramp)
    last = SLOTS - 1
    dolby = [slot if ts == last else [[z * 1e-5 for z in band] for band in slot] for ts, slot in enumerate(dolby)]
    got = analyse(dolby, ours, cand)
    cov = got.get("coverage", {}).get("H-A1") or {}
    want = {"cells": 32, "cells_total": 768, "slots": 1, "bands": 8, "objects": 4,
            "slots_without_cells": list(range(last))}
    problems = []
    if got["verdicts"]["H-A1"] != "supported":
        problems.append(f"the class changed: {got['verdicts']['H-A1']}")
    if {k: cov.get(k) for k in want} != want:
        problems.append(f"coverage {cov}, {want} expected")
    if "over measured cells" not in (got.get("verdict_scope") or {}).get("H-A1", ""):
        problems.append("the verdict does not say it is over the measured cells")
    if problems:
        return [f"coverage: {'; '.join(problems)}"]
    print(f"ok   joc_start_ratio coverage: slot 23 alone gives {got['verdicts']['H-A1']} "
          f"{got['verdict_scope']['H-A1']}")
    return []


def bank_known_answers(tables: Path | None) -> list[str]:
    """Through the synthesis and analysis bank: the candidate's own decode is
    `supported`, oadec's default is not, and the sharp curve misses."""
    try:
        import numpy as np  # noqa: PLC0415
    except ImportError:
        return ["numpy is needed for the known answers through the analysis bank"]
    sys.path.insert(0, str(HERE))
    import joc_qmf_reference as qmf  # noqa: PLC0415

    if tables:
        window, which = qmf.read_window(tables), "ETSI prot64"
    else:
        window, which = np.sin(np.pi * (np.arange(qmf.LENGTH) + 0.5) / qmf.LENGTH), "sine stand-in"
    rng = np.random.default_rng(20261129)
    slots = 3 * SLOTS
    dmx = rng.standard_normal((slots, qmf.N)) + 1j * rng.standard_normal((slots, qmf.N))
    gains = np.array([0.9, -0.5, 0.3])
    ramp = np.ones(slots)
    ramp[:SLOTS] = (np.arange(SLOTS) + 1) / SLOTS  # interpolation from a zero matrix (clause 7.6)

    def pcm(scale):
        # one object signal per object: its matrix gain times the downmix, ramped or not
        return [qmf.synthesis(scale[:, None] * g * dmx, window).real for g in gains]

    def planes(signals):
        a = [qmf.analysis(x, window)[:SLOTS] for x in signals]  # [obj][ts][sb]
        return np.transpose(np.array(a), (1, 2, 0)).tolist()

    ours = planes(pcm(ramp))
    cand = planes(pcm(np.ones(slots)))
    failures = []
    got = analyse(cand, ours, cand)
    if got["verdicts"]["H-A1"] != "supported":
        failures.append(f"bank ({which}): Dolby = candidate gives {got['verdicts']['H-A1']}")
    sharp = min(got["sharp_curve_error_descriptive"].values())
    if sharp <= LIMITS["slot_error_max"]:
        failures.append(f"bank ({which}): the sharp curve held ({sharp:.3g}); the rule change would be needless")
    got2 = analyse(ours, ours, cand)
    if got2["verdicts"]["H-A1"] != "unresolved":
        failures.append(f"bank ({which}): Dolby = oadec default gives {got2['verdicts']['H-A1']}")
    if not failures:
        print(f"ok   joc_start_ratio bank ({which}): candidate supported (slot error {got['slot_error']:.2g}), "
              f"default unresolved (slot error {got2['slot_error']:.2g}), sharp curve misses by {sharp:.2g}")
    return failures


def self_test(tables: Path | None) -> int:
    failures = ratio_known_answers() + bank_known_answers(tables)
    for f in failures:
        print(f"FAIL joc_start_ratio {f}")
    return 1 if failures else 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Frame 0 of a JOC stream in the QMF domain (round 7, M7.1).")
    ap.add_argument("--dolby", type=Path)
    ap.add_argument("--oadec", type=Path)
    ap.add_argument("--candidate", type=Path, help="the OwnMatrix candidate, through the same analysis")
    ap.add_argument("--floor-db", type=float, default=60.0)
    ap.add_argument("--tables", type=Path, default=Path(os.environ["OADEC_ETSI_TABLES"])
                    if os.environ.get("OADEC_ETSI_TABLES") else None)
    ap.add_argument("--out", type=Path)
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args(argv)
    if a.self_test:
        return self_test(a.tables)
    if not (a.dolby and a.oadec):
        ap.error("--dolby and --oadec are needed")
    try:
        result = analyse(load(a.dolby), load(a.oadec), load(a.candidate) if a.candidate else None, a.floor_db)
    except (ValueError, KeyError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    if a.out:
        a.out.write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")
    print(json.dumps(result["verdicts"]))
    for h, v in result["verdicts"].items():
        if v is not None:
            print(f"{h} {v} {result['verdict_scope'][h]}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Join two cuts of E-AC-3 streams end to end, and say where the join is.

Round 7 (M7.2) asks what a reference decoder does with the objects at a join:
where the JOC sequence counter starts again from 0 (a restart) and where it
jumps (a gap). The join is made of whole frame groups (an independent
substream and the dependent substreams after it, clause E.1.3.1.2), byte for
byte, with nothing rewritten: no field, no CRC, no protection word changes.

    python tools/ec3_splice.py --a A.ec3 --a-from 0 --a-groups 600 \\
        --b B.ec3 --b-from 0 --b-groups 650 -o out.ec3 --record splice.json
    python tools/ec3_splice.py --self-test

The record names both inputs and the output by SHA-256, and the join by the
index of the first group of B in the output (`splice_group`), its syncframe
index (`splice_frame`) and its byte offset. The frame boundaries come from
`ec3_structure.parse_frame`, the parse `ec3_cut.py` uses.

`--self-test` joins cuts of a fixture of the repository and checks that
`oadec verify --json` counts the counter pattern the join was made to have:
one restart for a join to a cut that starts at group 0, one gap for a join
that skips groups, none for the stream given back whole.

Exit codes: 0 written, 1 a self-test failed, 2 bad arguments or a cut the
input does not have.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import oadec_bin  # noqa: E402
from ec3_structure import parse_frame  # noqa: E402


def groups_of(data: bytes) -> list[tuple[int, int, int]]:
    """Every frame group: (byte offset, byte end, syncframes in it). A frame that
    does not parse with bytes after it is an error (round 7 fix 5): the stream
    does not silently end there. A last frame cut short by the end of the data
    ends the list, as before."""
    out: list[list[int]] = []
    off = 0
    while off + 6 <= len(data):
        f = parse_frame(data, off)
        if f is None or f["bytes"] <= 0:
            raise ValueError(f"no syncframe at byte {off} of {len(data)} (after {len(out)} groups)")
        if off + f["bytes"] > len(data):
            break
        if f["strmtyp"] != 1 or not out:
            out.append([off, off + f["bytes"], 1])
        else:
            out[-1][1] = off + f["bytes"]
            out[-1][2] += 1
        off += f["bytes"]
    return [(g[0], g[1], g[2]) for g in out]


def cut(data: bytes, first: int, count: int) -> tuple[bytes, int]:
    """Groups [first, first + count) of `data`, and their syncframe count."""
    groups = groups_of(data)
    if not 0 <= first or first + count > len(groups) or count <= 0:
        raise ValueError(f"groups {first}..{first + count} asked, the stream has {len(groups)}")
    sel = groups[first:first + count]
    return data[sel[0][0]:sel[-1][1]], sum(g[2] for g in sel)


def splice(a: bytes, a_from: int, a_groups: int, b: bytes, b_from: int, b_groups: int) -> tuple[bytes, dict]:
    head, head_frames = cut(a, a_from, a_groups)
    tail, tail_frames = cut(b, b_from, b_groups)
    out = head + tail
    record = {
        "tool": "ec3_splice",
        "a": {"sha256": hashlib.sha256(a).hexdigest(), "from_group": a_from, "groups": a_groups},
        "b": {"sha256": hashlib.sha256(b).hexdigest(), "from_group": b_from, "groups": b_groups},
        "output_sha256": hashlib.sha256(out).hexdigest(),
        "output_bytes": len(out),
        "splice_group": a_groups,
        "splice_frame": head_frames,
        "splice_byte": len(head),
        "frames": head_frames + tail_frames,
        "rewritten": False,
    }
    return out, record


# ---- self-test -----------------------------------------------------------------

FIXTURE = HERE.parent / "crates" / "oadec-cli" / "tests" / "fixtures" / "authored-scene.ec3"


def joc_counts(path: Path) -> dict:
    r = subprocess.run([oadec_bin.find(), "verify", "--json", str(path)], capture_output=True,
                       stdin=subprocess.DEVNULL)
    joc = json.loads(r.stdout).get("joc", {})
    return {"restarts": joc.get("seq_count_restarts"), "gaps": joc.get("seq_count_gaps"),
            "zero_frames": joc.get("rare_branch_frames", {}).get("seq-count-zero", [])}


def self_test() -> int:
    data = FIXTURE.read_bytes()
    n = len(groups_of(data))
    cases = [
        # name, (a_from, a_groups, b_from, b_groups), restarts, gaps, a frame the counter is 0 in
        ("whole", (0, n // 2, n // 2, n - n // 2), 0, 0, None),
        ("restart", (0, 30, 0, 30), 1, 0, 30),
        ("gap", (0, 20, 30, n - 30), 0, 1, None),
        ("one-group-gap", (0, 20, 21, n - 21), 0, 1, None),
    ]
    failed = 0
    with tempfile.TemporaryDirectory() as tmp:
        for name, (af, ag, bf, bg), restarts, gaps, zero_at in cases:
            out, rec = splice(data, af, ag, data, bf, bg)
            p = Path(tmp) / f"{name}.ec3"
            p.write_bytes(out)
            got = joc_counts(p)
            problems = []
            if name == "whole" and out != data:
                problems.append("the stream given back whole is not the input byte for byte")
            if got["restarts"] != restarts:
                problems.append(f"restarts {got['restarts']}, {restarts} expected")
            if got["gaps"] != gaps:
                problems.append(f"gaps {got['gaps']}, {gaps} expected")
            if zero_at is not None and zero_at not in got["zero_frames"]:
                problems.append(f"the counter is not 0 at frame {zero_at}: {got['zero_frames']}")
            if zero_at is not None and rec["splice_frame"] != zero_at:
                problems.append(f"the record puts the join at frame {rec['splice_frame']}")
            if problems:
                failed += 1
                print(f"FAIL ec3_splice {name}: {'; '.join(problems)}")
            else:
                print(f"ok   ec3_splice {name}: restarts {got['restarts']}, gaps {got['gaps']}, "
                      f"join at frame {rec['splice_frame']}")
    # a sync error in the middle: an error, not a stream that silently ends there (round 7 fix 5)
    broken = bytearray(data)
    at = groups_of(data)[n // 2][0]
    broken[at:at + 2] = b"\x00\x00"
    try:
        got = groups_of(bytes(broken))
        failed += 1
        print(f"FAIL ec3_splice mid-sync-error: {len(got)} of {n} groups and no error")
    except ValueError as e:
        print(f"ok   ec3_splice mid-sync-error: {e}")
    return 1 if failed else 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Join two cuts of E-AC-3 streams (round 7, M7.2).")
    ap.add_argument("--a", type=Path)
    ap.add_argument("--a-from", type=int, default=0)
    ap.add_argument("--a-groups", type=int)
    ap.add_argument("--b", type=Path)
    ap.add_argument("--b-from", type=int, default=0)
    ap.add_argument("--b-groups", type=int)
    ap.add_argument("-o", "--output", type=Path)
    ap.add_argument("--record", type=Path)
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args(argv)
    if a.self_test:
        return self_test()
    if not (a.a and a.b and a.output and a.a_groups and a.b_groups):
        ap.error("--a, --a-groups, --b, --b-groups and -o are needed")
    try:
        out, rec = splice(a.a.read_bytes(), a.a_from, a.a_groups, a.b.read_bytes(), a.b_from, a.b_groups)
    except ValueError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    a.output.write_bytes(out)
    if a.record:
        a.record.write_text(json.dumps(rec, indent=1) + "\n", encoding="utf-8")
    print(f"joined at group {rec['splice_group']} (frame {rec['splice_frame']}, byte {rec['splice_byte']}) "
          f"-> {a.output.name} ({rec['output_sha256'][:16]})")
    return 0


if __name__ == "__main__":
    sys.exit(main())

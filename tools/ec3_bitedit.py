#!/usr/bin/env python3
"""Change one region of an E-AC-3 stream on purpose, and nothing else.

Round 7 asks a reference decoder which bits of a frame it guards: a frame
whose audio block bits changed may be refused while one whose informational
metadata changed is not. To ask that, the change has to land in one named
region and leave every other bit where it was. This tool takes the positions
of the regions from the decoder's own parse (`oadec eac3-fields --json`); it
parses no frame itself.

    python tools/ec3_bitedit.py in.ec3 out.ec3 --region mantissa --frame 300 --block 5
    python tools/ec3_bitedit.py in.ec3 out.ec3 --region bsi-dialnorm --frame all --delta 1
    python tools/ec3_bitedit.py in.ec3 out.ec3 --region identity --record edit.json
    python tools/ec3_bitedit.py --self-test

Regions:
  identity              no change (the control: the tool's own path, byte for byte)
  mantissa              flip one bit of the mantissas of a block (`--block`, `--bit`)
  infomdat              flip one bit of the informational metadata (`--bit`, default 3:
                        `copyrightb`, clause E.1.2.2); refused where `infomdate` is 0
  skipfill              flip one bit of the skip-field bytes no EMDF container takes
  pad-word              add one zero 16-bit word after the last audio block (`frmsiz` + 1)
  protection-primary    flip one bit of an EMDF container's primary protection word
  protection-secondary  flip one bit of its secondary protection word
  payload-byte          flip one bit of a payload (`--payload-id`, `--bit` from its first bit)
  bsi-dialnorm          move `dialnorm` by `--delta` codes (1 dB each), kept in 1..31

After the change every frame's CRC words are written again (`oadec repair`),
so a decoder reads the change and not a CRC failure. The EMDF protection words
are never computed: that is keyed, and nothing here holds a key or looks for
one. Then the result is checked: `oadec verify` must call it clean, the number
of EMDF containers must be the input's, and the parse of every changed frame
must keep the layout of the input's (the pad word shifts only the tail). A
result that fails a check is not an experiment and is removed (exit 3).

Exit codes: 0 written, 1 a tool failed, 2 refused (a region the frame does not
have, bad arguments), 3 the result failed its own check.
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

REGIONS = ("identity", "mantissa", "infomdat", "skipfill", "pad-word", "protection-primary",
           "protection-secondary", "payload-byte", "bsi-dialnorm")
EXIT_TOOL, EXIT_REFUSED, EXIT_CHECK = 1, 2, 3


class Refused(Exception):
    pass


class CheckFailed(Exception):
    pass


def oadec(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([oadec_bin.find(), *args], capture_output=True, stdin=subprocess.DEVNULL)


def fields_of(path: Path) -> dict:
    r = oadec("eac3-fields", "--json", str(path))
    if r.returncode != 0:
        raise RuntimeError(f"oadec eac3-fields: {r.stderr.decode(errors='replace').strip()}")
    return json.loads(r.stdout)


def verify_of(path: Path) -> dict:
    r = oadec("verify", "--json", str(path))
    try:
        return json.loads(r.stdout)
    except json.JSONDecodeError as e:
        raise RuntimeError(f"oadec verify: {r.stderr.decode(errors='replace').strip()}") from e


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# ---- bits --------------------------------------------------------------------

def get_bit(buf: bytearray | bytes, at: int) -> int:
    return buf[at // 8] >> (7 - at % 8) & 1


def flip_bit(buf: bytearray, at: int) -> None:
    buf[at // 8] ^= 1 << (7 - at % 8)


def put_bits(buf: bytearray, at: int, n: int, value: int) -> None:
    for i in range(n):
        bit = value >> (n - 1 - i) & 1
        p = at + i
        if bit:
            buf[p // 8] |= 1 << (7 - p % 8)
        else:
            buf[p // 8] &= ~(1 << (7 - p % 8)) & 0xFF


def get_bits(buf: bytes, at: int, n: int) -> int:
    v = 0
    for i in range(n):
        v = v << 1 | get_bit(buf, at + i)
    return v


def insert_zero_bits(buf: bytes, at: int, n: int) -> bytearray:
    """`buf` with `n` zero bits inserted at bit `at` (n a multiple of 8, so
    the result stays whole bytes)."""
    total = len(buf) * 8
    out = bytearray(len(buf) + n // 8)
    for i in range(at):
        if get_bit(buf, i):
            out[i // 8] |= 1 << (7 - i % 8)
    for i in range(at, total):
        if get_bit(buf, i):
            j = i + n
            out[j // 8] |= 1 << (7 - j % 8)
    return out


# ---- regions -----------------------------------------------------------------

def _pick(span: list[int], bit: int | None) -> int:
    start, end = span
    if end <= start:
        raise Refused("the region is empty in this frame")
    off = (end - start) // 2 if bit is None else bit
    if not 0 <= off < end - start:
        raise Refused(f"bit {off} is outside the region ({end - start} bits)")
    return start + off


def _container(fields: dict, index: int) -> dict:
    emdf = fields.get("emdf") or []
    if index >= len(emdf):
        raise Refused(f"the frame carries {len(emdf)} EMDF container(s), not container {index}")
    return emdf[index]


def edit_frame(frame: bytes, entry: dict, a) -> tuple[bytes, dict]:
    """The frame with the region changed, and what was changed."""
    if entry.get("syntax") != "eac3":
        raise Refused("not an E-AC-3 syncframe")
    fields = entry.get("fields")
    if fields is None:
        raise Refused(f"the frame did not parse: {entry.get('error')}")
    buf = bytearray(frame)
    region = a.region
    if region == "identity":
        return bytes(buf), {"region": region}
    if region == "infomdat":
        span = fields.get("infomdat")
        if span is None:
            raise Refused("the frame carries no informational metadata (infomdate 0)")
        at = _pick(span, a.bit if a.bit is not None else 3)
        flip_bit(buf, at)
        return bytes(buf), {"region": region, "bit": at}
    if region == "mantissa":
        blocks = fields["blocks"]
        if a.block >= len(blocks) or blocks[a.block] is None or blocks[a.block].get("mantissas") is None:
            raise Refused(f"block {a.block} has no recorded mantissa range")
        at = _pick(blocks[a.block]["mantissas"], a.bit)
        flip_bit(buf, at)
        return bytes(buf), {"region": region, "block": a.block, "bit": at}
    if region == "skipfill":
        fill = fields.get("skip_fill") or []
        if not fill:
            raise Refused("the frame has no skip-field bytes outside an EMDF container")
        at = _pick(fill[0], a.bit)
        flip_bit(buf, at)
        return bytes(buf), {"region": region, "bit": at}
    if region in ("protection-primary", "protection-secondary"):
        c = _container(fields, a.container)
        word = c["protection"]["primary" if region.endswith("primary") else "secondary"]
        if word is None:
            raise Refused(f"container {a.container} has no {region.split('-')[1]} protection word")
        at = _pick(word, a.bit if a.bit is not None else 0)
        flip_bit(buf, at)
        return bytes(buf), {"region": region, "container": a.container, "bit": at}
    if region == "payload-byte":
        c = _container(fields, a.container)
        spans = [p["span"] for p in c["payloads"] if a.payload_id is None or p["id"] == a.payload_id]
        if not spans:
            raise Refused(f"container {a.container} carries no payload {a.payload_id}")
        at = _pick(spans[0], a.bit if a.bit is not None else 0)
        flip_bit(buf, at)
        return bytes(buf), {"region": region, "container": a.container, "payload_id": a.payload_id, "bit": at}
    if region == "bsi-dialnorm":
        field = entry.get("bsi", {}).get("dialnorm")
        if field is None:
            raise Refused("no dialnorm position (the fixed position disagreed with the parse)")
        start, end = field["span"]
        old = field["value"]
        new = old + a.delta
        if not 1 <= new <= 31:
            raise Refused(f"dialnorm {old} + {a.delta} leaves 1..31")
        put_bits(buf, start, end - start, new)
        return bytes(buf), {"region": region, "span": [start, end], "from": old, "to": new}
    if region == "pad-word":
        frmsiz = entry["bsi"].get("frmsiz")
        if frmsiz is None or frmsiz["value"] + 1 > 2047:
            raise Refused("frmsiz cannot grow by one word")
        at = fields["audio_end"]
        out = insert_zero_bits(bytes(buf), at, 16)
        start, end = frmsiz["span"]
        put_bits(out, start, end - start, frmsiz["value"] + 1)
        return bytes(out), {"region": region, "inserted_at": at, "frmsiz": [frmsiz["value"], frmsiz["value"] + 1]}
    raise Refused(f"unknown region {region}")


def _layout(entry: dict) -> dict:
    """What a change of one region must leave as it was: where every block,
    container, payload and protection word stands."""
    f = entry.get("fields") or {}
    return {
        "blocks": [(b or {}).get("end") for b in f.get("blocks", [])],
        "mantissas": [(b or {}).get("mantissas") for b in f.get("blocks", [])],
        "emdf": [(c["span"], [p["span"] for p in c["payloads"]], c["protection"]["primary"],
                  c["protection"]["secondary"]) for c in f.get("emdf", [])],
        "audio_end": f.get("audio_end"),
    }


def edit(src: Path, dst: Path, a) -> dict:
    for what in ("block", "container"):
        if getattr(a, what, 0) is not None and getattr(a, what, 0) < 0:
            # a negative index would pick from the end (round 7 fix 5)
            raise Refused(f"--{what} {getattr(a, what)} is negative")
    data = src.read_bytes()
    doc = fields_of(src)
    frames = doc["frames"]
    if doc.get("sync_errors") or doc.get("bytes_skipped"):
        raise Refused("the input has sync errors or skipped bytes; edit a clean stream")
    wanted = range(len(frames)) if a.frame == "all" else [int(a.frame)]
    if a.frame != "all" and not 0 <= int(a.frame) < len(frames):
        raise Refused(f"frame {a.frame} is not in the stream ({len(frames)} frames)")
    out = bytearray()
    edits, refused = [], []
    pos = 0
    for i, entry in enumerate(frames):
        off, n = entry["offset"], entry["bytes"]
        out += data[pos:off]
        frame = data[off:off + n]
        if i in wanted:
            try:
                frame, what = edit_frame(frame, entry, a)
                edits.append({"frame": i, **what})
            except Refused as e:
                if a.frame != "all":
                    raise
                refused.append({"frame": i, "why": str(e)})
        out += frame
        pos = off + n
    out += data[pos:]
    if not edits:
        raise Refused(f"no frame has the region {a.region}: {refused[0]['why'] if refused else 'no frame'}")
    with tempfile.TemporaryDirectory() as tmp:
        raw = Path(tmp) / "edited.ec3"
        raw.write_bytes(bytes(out))
        r = oadec("repair", str(raw), "-o", str(dst))
        if r.returncode != 0:
            dst.unlink(missing_ok=True)
            raise RuntimeError(f"oadec repair: {r.stderr.decode(errors='replace').strip()}")
    try:
        checks = check(src, dst, doc, edits, a.region)
    except (CheckFailed, RuntimeError):
        # an output whose check failed, or could not run, is not left behind (round 7 fix 5)
        dst.unlink(missing_ok=True)
        raise
    record = {
        "tool": "ec3_bitedit",
        "region": a.region,
        "frames_asked": a.frame,
        "input_sha256": sha256(data),
        "output_sha256": sha256(dst.read_bytes()),
        "edits": edits,
        "frames_without_the_region": len(refused),
        "checks": checks,
        "protection_recomputed": False,
    }
    return record


def check(src: Path, dst: Path, before: dict, edits: list[dict], region: str) -> dict:
    """The tool's own conditions on its output; a failure is CheckFailed."""
    v_in, v_out = verify_of(src), verify_of(dst)
    after = fields_of(dst)
    problems = []
    if not v_out.get("clean"):
        problems.append("oadec verify does not call the result clean")
    n_in = v_in.get("emdf", {}).get("containers")
    n_out = v_out.get("emdf", {}).get("containers")
    if n_in != n_out:
        problems.append(f"EMDF containers {n_in} -> {n_out}")
    if len(after["frames"]) != len(before["frames"]):
        problems.append(f"frames {len(before['frames'])} -> {len(after['frames'])}")
    else:
        for e in edits:
            i = e["frame"]
            lb, la = _layout(before["frames"][i]), _layout(after["frames"][i])
            if region == "pad-word":
                # the tail moved by the word; the blocks and containers did not
                la["audio_end"] = lb["audio_end"]
            if lb != la:
                problems.append(f"frame {i}: the layout of the frame changed")
                break
    if problems:
        raise CheckFailed("; ".join(problems))
    return {"verify_clean": True, "emdf_containers": n_out, "layout_kept": True}


# ---- self-test -----------------------------------------------------------------

FIXTURE = HERE.parent / "crates" / "oadec-cli" / "tests" / "fixtures" / "authored-scene.ec3"
# infomdate 0 in every frame
NO_INFO = HERE.parent / "crates" / "oadec-eac3" / "tests" / "fixtures" / "eac3-20-coupled.ec3"


def _args(region: str, **kw) -> argparse.Namespace:
    base = dict(region=region, frame="10", block=5, bit=None, container=0, payload_id=None, delta=1)
    base.update(kw)
    return argparse.Namespace(**base)


def _frames(path: Path) -> list[bytes]:
    data = path.read_bytes()
    return [data[f["offset"]:f["offset"] + f["bytes"]] for f in fields_of(path)["frames"]]


def bitedit_identity_leaves_the_stream_byte_identical(tmp: Path) -> None:
    out = tmp / "identity.ec3"
    rec = edit(FIXTURE, out, _args("identity", frame="all"))
    assert out.read_bytes() == FIXTURE.read_bytes(), "the identity edit changed bytes"
    assert rec["input_sha256"] == rec["output_sha256"]


def bitedit_mantissa_flip_keeps_verify_clean_and_emdf_count(tmp: Path) -> None:
    out = tmp / "mantissa.ec3"
    rec = edit(FIXTURE, out, _args("mantissa", frame="10", block=5))
    assert rec["checks"]["verify_clean"] and rec["checks"]["layout_kept"]
    a, b = _frames(FIXTURE), _frames(out)
    assert len(a) == len(b)
    assert [i for i in range(len(a)) if a[i] != b[i]] == [10], "a frame other than 10 changed"
    # the flipped bit and the CRC word are the only differences
    diff = [i for i in range(len(a[10]) * 8) if get_bit(a[10], i) != get_bit(b[10], i)]
    at = rec["edits"][0]["bit"]
    assert at in diff and all(i == at or i >= len(a[10]) * 8 - 16 for i in diff), diff[:8]


def bitedit_pad_word_changes_only_frmsiz_tail_and_crc(tmp: Path) -> None:
    out = tmp / "pad.ec3"
    rec = edit(FIXTURE, out, _args("pad-word", frame="7"))
    a, b = _frames(FIXTURE), _frames(out)
    assert [i for i in range(len(a)) if a[i] != b[i]] == [7]
    fa, fb = a[7], b[7]
    assert len(fb) == len(fa) + 2
    at = rec["edits"][0]["inserted_at"]
    na, nb = len(fa) * 8, len(fb) * 8
    assert get_bits(fb, 21, 11) == get_bits(fa, 21, 11) + 1, "frmsiz"
    assert all(get_bit(fa, i) == get_bit(fb, i) for i in range(0, 21)), "before frmsiz"
    assert all(get_bit(fa, i) == get_bit(fb, i) for i in range(32, at)), "between frmsiz and the word"
    assert all(get_bit(fb, i) == 0 for i in range(at, at + 16)), "the inserted word"
    assert all(get_bit(fa, i) == get_bit(fb, i + 16) for i in range(at, na - 16)), "the tail before crc2"
    assert nb - 16 == na  # crc2 closes both frames


def bitedit_infomdat_flip_changes_only_copyrightb_and_crc(tmp: Path) -> None:
    out = tmp / "infomdat.ec3"
    rec = edit(FIXTURE, out, _args("infomdat", frame="4"))
    a, b = _frames(FIXTURE), _frames(out)
    assert [i for i in range(len(a)) if a[i] != b[i]] == [4]
    at = rec["edits"][0]["bit"]
    span = fields_of(FIXTURE)["frames"][4]["fields"]["infomdat"]
    assert at == span[0] + 3, "copyrightb is the fourth bit of infomdat"
    diff = [i for i in range(len(a[4]) * 8) if get_bit(a[4], i) != get_bit(b[4], i)]
    assert at in diff and all(i == at or i >= len(a[4]) * 8 - 16 for i in diff), diff[:8]


def bitedit_refuses_a_region_the_frame_does_not_have(tmp: Path) -> None:
    for source, region, kw in ((FIXTURE, "skipfill", {}), (NO_INFO, "infomdat", {}),
                               (FIXTURE, "mantissa", {"block": 6}),
                               (FIXTURE, "protection-primary", {"container": 1})):
        out = tmp / f"refused-{region}.ec3"
        try:
            edit(source, out, _args(region, **kw))
        except Refused:
            assert not out.exists(), f"{region}: an output was written"
            continue
        raise AssertionError(f"{region}: not refused")


def bitedit_refuses_a_negative_block_or_container(tmp: Path) -> None:
    """A negative index would pick a block or container from the end (round 7 fix 5)."""
    for region, kw in (("mantissa", {"block": -1}), ("protection-primary", {"container": -1})):
        out = tmp / f"negative-{region}.ec3"
        try:
            edit(FIXTURE, out, _args(region, **kw))
        except Refused:
            assert not out.exists(), f"{region}: an output was written"
            continue
        raise AssertionError(f"{region} {kw}: not refused")


def bitedit_removes_the_output_when_its_check_cannot_run(tmp: Path) -> None:
    """oadec verify or eac3-fields failing inside the check leaves no output (round 7 fix 5)."""
    global verify_of
    out = tmp / "check-error.ec3"
    real = verify_of

    def broken(path: Path) -> dict:
        if Path(path) == out:
            raise RuntimeError("oadec verify: made to fail by the self-test")
        return real(path)
    verify_of = broken
    try:
        edit(FIXTURE, out, _args("identity", frame="all"))
    except RuntimeError:
        assert not out.exists(), "the output stayed after its check failed to run"
        return
    finally:
        verify_of = real
    raise AssertionError("the failing check did not stop the edit")


SELF_TESTS = (
    bitedit_refuses_a_negative_block_or_container,
    bitedit_removes_the_output_when_its_check_cannot_run,
    bitedit_identity_leaves_the_stream_byte_identical,
    bitedit_mantissa_flip_keeps_verify_clean_and_emdf_count,
    bitedit_pad_word_changes_only_frmsiz_tail_and_crc,
    bitedit_infomdat_flip_changes_only_copyrightb_and_crc,
    bitedit_refuses_a_region_the_frame_does_not_have,
)


def self_test() -> int:
    failed = 0
    with tempfile.TemporaryDirectory() as tmp:
        for test in SELF_TESTS:
            try:
                test(Path(tmp))
                print(f"ok   {test.__name__}")
            except (AssertionError, Refused, CheckFailed, RuntimeError) as e:
                failed += 1
                print(f"FAIL {test.__name__}: {type(e).__name__}: {e}")
    return 1 if failed else 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Change one region of an E-AC-3 stream (round 7, M6).")
    ap.add_argument("input", nargs="?", type=Path)
    ap.add_argument("output", nargs="?", type=Path)
    ap.add_argument("--region", choices=REGIONS)
    ap.add_argument("--frame", default="all", help="syncframe index (as eac3-fields counts) or 'all'")
    ap.add_argument("--block", type=int, default=5, help="audio block of a mantissa edit")
    ap.add_argument("--bit", type=int, help="bit offset inside the region (default: its middle, "
                                            "or its first bit for a word or payload)")
    ap.add_argument("--container", type=int, default=0, help="EMDF container of the frame, counted from 0")
    ap.add_argument("--payload-id", type=int)
    ap.add_argument("--delta", type=int, default=1, help="dialnorm change in codes (1 dB each)")
    ap.add_argument("--record", type=Path, help="write what was changed, with SHA-256s, as JSON")
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args(argv)
    if a.self_test:
        return self_test()
    if not (a.input and a.output and a.region):
        ap.error("input, output and --region are needed")
    if a.frame != "all" and not a.frame.isdigit():
        ap.error("--frame is a number or 'all'")
    try:
        rec = edit(a.input, a.output, a)
    except Refused as e:
        print(f"refused: {e}", file=sys.stderr)
        return EXIT_REFUSED
    except CheckFailed as e:
        print(f"the result failed its check and was removed: {e}", file=sys.stderr)
        return EXIT_CHECK
    except RuntimeError as e:
        print(f"error: {e}", file=sys.stderr)
        return EXIT_TOOL
    if a.record:
        a.record.write_text(json.dumps(rec, indent=1) + "\n", encoding="utf-8")
    print(f"{a.region}: {len(rec['edits'])} frame(s) changed -> {a.output.name} ({rec['output_sha256'][:16]})")
    return 0


if __name__ == "__main__":
    sys.exit(main())

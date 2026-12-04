#!/usr/bin/env python3
"""What the JOC objects would be around a discontinuity of the sequence
counter under each candidate rule, rebuilt from a dump of
`examples/joc_tap.rs` in float64 numpy, and how far each is from a decode of
the same stream by another decoder.

Round 8, WP1. A splice (a zero of `joc_seq_count` after the first frame) and
a gap (a count that does not follow the one before and is not zero) leave
the standard silent on what follows (TS 103 420 clause 6.3.3.3). The rules
measured against Dolby's decoder change only the matrices of the frame of the
event and of the frame after it, so each candidate is the tap's own matrices
with those two frames replaced, over the tap's own downmix, through a
synthesis bank of its own started two frames before the event; outside what
the two frames reach the tap's objects stand as they are. The banks before
the matrix are continuous in every candidate here, as in the decode the tap
made, and a muted frame gives exact zeros where nothing else reaches.

The candidates, for the event in frame `k` with data points `dq_f` (the last
data point of frame `f`, which the last slot of a frame always meets) and
the interpolation weights `w_f(ts)` of each frame (`m = prev + w (dq - prev)`
for one data point, read off the tap's own matrices):

- `continue`: frame `k` from the history `dq_{k-1}`, as if nothing happened
  (the decode at a gap);
- `reset-ramp`: frame `k` from the zero history (the decode at a splice;
  hypothesis H-A2 at a gap);
- `own-matrix`: frame `k` from its own data point, so it meets `dq_k`;
- `hold`: frame `k` meets `dq_{k-1}` in every slot;
- `envelope`: frame `k` is `(ts + 1) / 24` of `continue` (round 8 audit's
  multiplicative alternative to `reset-ramp`);
- `mute-keep-own` (H-A1): frame `k` is zero; frame `k + 1` from `dq_k`;
- `mute-forget` (H-B1, the round 7 switch `splice_mute`, taken out in round
  8): frame `k` is zero;
  frame `k + 1` from the zero history, so `w_{k+1} dq_{k+1}`.

Every candidate but `mute-forget` gives frame `k + 1` the history `dq_k`.
`mute-forget` uses `dq_{k+1}`, the frame's own data point, and not the
matrices the tap's decode interpolated for frame `k + 1` from `dq_k`:
ramping those again is the error of the round 8 research script
(`hb2_m72d.py:135`), which the self-test holds this tool against with
matrices that move from frame to frame.

The tap must be of a decode with every switch off (`first_frame` printed,
`splice` reset-ramp, `gap` ignore, no `reset_banks`; a round 7 dump with
`splice_mute` is refused as well), so that the history its decode used for
each frame is known: zero at a splice the dump marks `reset`, the data point
before otherwise. A frame whose matrices are not one data point away from
that history (two data points) is refused.

The last slot of a frame meets the frame's last data point only where the
frame codes it and reaches it, so the tool reads what the dump records of
every frame and object (`frame_objects`, `steep_reading`) and refuses
(`Unmodelled`) what it cannot build, never guessing:

- a steep slope whose last switch the frame never reaches (`joc_offset_ts`,
  the later of two, 25 or more under the measured reading, the frame then
  ending on its history or on its first data point),
  in any frame from `k - 2` to `k + 1`, the frames whose last slot is read
  as a data point;
- an object absent from the payload (`b_joc_obj_present` 0, or no payload)
  in frame `k` or `k + 1`, the two frames the candidates rebuild: the decode
  held its history there, which is no data point of the frame;
- a run of zeros of the counter: `k + 1` marked `reset` too, or `k - 1` as
  well as `k`;
- a dump that does not record the frames (one from before round 8, WP1c).

A dump whose matrices are held back by `lag` slots is read with them where
they are: frame `f` meets slots `24 f + lag` on. The windows below move with
what the matrices meet, `64 lag - (D - 1473)` samples: `64 lag` under
`--joc-lag`, nothing under a longer `--joc-low-fir`, whose default lag holds
the matrices back as far as its operator holds the downmix (the object
delay grows by as much).

    python tools/joc_discontinuity.py --tables <ts_103420_tables.c|zip> \\
        --tap <dir> --frame <k> [--dolby <objects.f32> --dolby-channels 16 \\
        --dolby-first 1] [--out <json>]
    python tools/test_joc_discontinuity.py

`--dolby` is interleaved float32 with object `o` in channel `o + first`,
aligned with the objects of the tap (Dolby's `drop-delay` against the
object delay the dump gives). Both sides are clipped to +/-1 before any
comparison, as the round 8 plan has it. Windows, in object samples from
`J = 1536 k`, worked out from the object delay `D` of the dump (1473):
`zero` from one past what slot `24 k - 1` last reaches to what slot
`24 (k + 1)` first reaches, `[J - 64 + 640 - D, J + 1536 + 1 - D)` =
`[J - 897, J + 64)`; `A_last [J - 1536, J - 897)`; `B_first [J + 64, J + 1536)`;
`B_second [J + 1536, J + 3072)`; and the frames `k - 1` and `k` themselves,
`[J - 1536, J)` and `[J, J + 1536)`. A window that comes to nothing is
refused, never compared.

Exit codes: 0 done, 1 the tap cannot be modelled, 2 bad arguments.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))

import joc_qmf_reference as qmf  # noqa: E402

N = qmf.N  # subbands and samples a slot
SLOTS = 24  # time slots of a frame of six blocks
FRAME = SLOTS * N
TAIL = qmf.LENGTH // N  # slots a synthesis step reaches
# the object delay of a decode whose matrices meet the samples they were
# coded for: the core decoder's, the synthesis bank's, and the hold of the
# operator on the lowest subband, whose ten slots are the matrix alignment
# (`oadec_joc::MATRIX_ALIGN`); 1473
ALIGNED_DELAY = qmf.DECODER_DELAY + qmf.LENGTH - N + 1 + N * qmf.LOW_REACH

MODELS = (
    "continue",
    "reset-ramp",
    "own-matrix",
    "hold",
    "envelope",
    "mute-keep-own",
    "mute-forget",
)


class Unmodelled(Exception):
    """The tap cannot be modelled as asked."""


def windows(object_delay: int, lag: int = 0) -> dict:
    """The windows, relative to `J = 1536 k`, half-open. Slot `g` reaches the
    object samples `64 g + 1 - D` to `64 g + LENGTH - 1 - D` (the first tap of
    the prototype is zero), so the zero run of a muted frame starts one past
    what slot `24 k - 1 + lag` reaches and ends where slot `24 (k + 1) + lag`
    starts. The samples are held back by `D - ALIGNED_DELAY` (a longer
    `--joc-low-fir`, 64 a slot of reach beyond ten) and the matrices by
    `64 lag`, so every window moves by the difference: `64 lag` under
    `--joc-lag`, nothing under a longer `--joc-low-fir` with the lag it sets.
    Raises `Unmodelled` for an object delay of no whole slot beyond
    `ALIGNED_DELAY`, which no decode has."""
    held = object_delay - ALIGNED_DELAY
    if held % N:
        raise Unmodelled(f"object delay {object_delay}: not {ALIGNED_DELAY} and whole slots")
    later = N * lag - held
    delay = object_delay - N * lag
    zero = (-N + qmf.LENGTH - delay, FRAME + 1 - delay)
    return {
        "A_last": (-FRAME + later, zero[0]),
        "zero": zero,
        "B_first": (zero[1], FRAME + later),
        "B_second": (FRAME + later, 2 * FRAME + later),
        "frame_k_minus_1": (-FRAME + later, later),
        "frame_k": (later, FRAME + later),
    }


# ---------------------------------------------------------------------------
# frames and weights


def frame_matrices(matrix: np.ndarray, lag: int, f: int) -> np.ndarray:
    """Frame `f`'s interpolated matrices, `[ts, obj, ch, sb]`: the applied
    matrix of slot `t` is the interpolated one of slot `t - lag`."""
    start = SLOTS * f + lag
    if f < 0 or start + SLOTS > len(matrix):
        raise Unmodelled(f"frame {f} is not in the tap")
    return np.asarray(matrix[start:start + SLOTS], dtype=np.float64)


def smooth_weights() -> np.ndarray:
    """The weights of a smooth frame with one data point (clause 6.6.5)."""
    return (np.arange(SLOTS) + 1.0) / SLOTS


def frame_weights(m: np.ndarray, prev: np.ndarray, dq: np.ndarray, tol: float = 1e-6):
    """`w[ts, obj]` with `m = prev + w (dq - prev)` in every channel and
    subband of an object, by least squares, and the objects whose weights
    were assumed smooth because their data point is their history (nothing
    to read them off). Raises `Unmodelled` for an object the frame does not
    fit with one data point."""
    step = dq - prev  # [obj, ch, sb]
    den = np.sum(step * step, axis=(1, 2))
    num = np.einsum("tocs,ocs->to", m - prev[None], step)
    scale = np.max(np.abs(step), axis=(1, 2))
    known = scale > 1e-12
    w = np.empty(num.shape)
    w[:, known] = num[:, known] / den[known]
    w[:, ~known] = smooth_weights()[:, None]
    fit = prev[None] + w[:, :, None, None] * step[None]
    bad = []
    for o in np.flatnonzero(known):
        misfit = np.max(np.abs(fit[:, o] - m[:, o])) / scale[o]
        if misfit > tol:
            bad.append(int(o))
    for o in np.flatnonzero(~known):
        if np.max(np.abs(m[:, o] - prev[o][None])) > 1e-12:
            bad.append(int(o))
    if bad:
        raise Unmodelled(f"objects {sorted(bad)}: not one data point from the history")
    return w, [int(o) for o in np.flatnonzero(~known)]


def interpolate(prev: np.ndarray, dq: np.ndarray, w: np.ndarray) -> np.ndarray:
    """`[ts, obj, ch, sb]` from a history, a data point and the weights."""
    return prev[None] + w[:, :, None, None] * (dq - prev)[None]


def reset_frames(index: dict) -> set:
    """The frames the tap's decode marked as following a splice."""
    return {s[0] for s in index["slots"] if s[3] and not s[4] and s[1] == 0}


def read_frames(matrix: np.ndarray, lag: int, resets: set, k: int):
    """`dq`, `w`, `m_tap` for frames `k - 1` to `k + 1` (and `m_tap`, `dq`
    for `k - 2`), and per frame the objects whose weights were assumed."""
    if k < 2:
        raise Unmodelled("the event needs two frames before it")
    m_tap = {f: frame_matrices(matrix, lag, f) for f in range(k - 2, k + 2)}
    dq = {f: m_tap[f][-1] for f in m_tap}
    w, assumed = {}, {}
    for f in (k - 1, k, k + 1):
        prev = np.zeros_like(dq[f - 1]) if f in resets else dq[f - 1]
        w[f], assumed[f] = frame_weights(m_tap[f], prev, dq[f])
    return dq, w, m_tap, assumed


# ---------------------------------------------------------------------------
# the candidates


def model_frames(model: str, dq: dict, w: dict, m_tap: dict, k: int) -> tuple:
    """Frames `k` and `k + 1` of `model`, each `[ts, obj, ch, sb]`.

    `dq[f]` the data points, `w[f]` the weights, `m_tap[f]` the tap's own
    matrices, for `f` in `k - 1, k, k + 1`."""
    zero = np.zeros_like(dq[k])
    cont = interpolate(dq[k - 1], dq[k], w[k])
    after = interpolate(dq[k], dq[k + 1], w[k + 1])
    shape = m_tap[k].shape
    if model == "continue":
        return cont, after
    if model == "reset-ramp":
        return interpolate(zero, dq[k], w[k]), after
    if model == "own-matrix":
        return np.broadcast_to(dq[k], shape).copy(), after
    if model == "hold":
        return np.broadcast_to(dq[k - 1], shape).copy(), after
    if model == "envelope":
        return smooth_weights()[:, None, None, None] * cont, after
    if model == "mute-keep-own":
        return np.zeros(shape), after
    if model == "mute-forget":
        # from the zero history to the frame's own data point dq[k + 1];
        # never the tap's frame k + 1, which is interpolated from dq[k]
        return np.zeros(shape), interpolate(zero, dq[k + 1], w[k + 1])
    raise ValueError(model)


# ---------------------------------------------------------------------------
# objects


def objects_of(downmix: np.ndarray, matrix: np.ndarray) -> np.ndarray:
    """`[slot, obj, sb]` complex: what `matrix` (`[slot, obj, ch, sb]`) makes
    of the downmix (`[slot, ch, sb]` complex), clause 6.6.6."""
    return np.einsum("tocs,tcs->tos", matrix, downmix)


def synthesised(q: np.ndarray, window: np.ndarray) -> np.ndarray:
    """`[sample, obj]`: subband samples `[slot, obj, sb]` through a synthesis
    bank that starts empty; output sample `64 t + i` is the `i`-th of step
    `t`."""
    return np.stack([qmf.synthesis(q[:, o], window) for o in range(q.shape[1])], axis=1)


def candidate(model: str, tap: dict, window: np.ndarray, k: int, frames=None) -> np.ndarray:
    """`[sample, obj]`: the tap's objects with frames `k` and `k + 1` as
    `model` makes them, in the samples of `pcm_objects`.

    The objects are synthesised again from two frames before the event
    (`s0`) to two frames after the second changed one (`s1`), from an empty
    bank. A synthesis sample `s` is complete when every slot that reaches it
    (`s // 64 - 9` to `s // 64`) is in that span, so the samples from
    `64 (s0 + TAIL)` to `64 s1` replace the tap's; they hold everything the
    two changed frames reach."""
    index = tap["index"]
    lag = index["lag"]
    dq, w, m_tap, _ = frames or read_frames(tap["matrix"], lag, reset_frames(index), k)
    mk, mk1 = model_frames(model, dq, w, m_tap, k)
    first = SLOTS * k + lag
    s0 = first - 2 * SLOTS
    s1 = min(len(tap["matrix"]), first + 4 * SLOTS)
    if s0 < 0 or s1 - (first + 2 * SLOTS) < TAIL:
        raise Unmodelled(f"frame {k} is too near an end of the tap")
    matrix = np.array(tap["matrix"][s0:s1], dtype=np.float64)
    matrix[first - s0:first - s0 + SLOTS] = mk
    matrix[first - s0 + SLOTS:first - s0 + 2 * SLOTS] = mk1
    downmix = qmf.complex_plane(np.asarray(tap["downmix"][s0:s1]))
    local = synthesised(objects_of(downmix, matrix), window)
    pcm = np.array(tap["pcm_objects"], dtype=np.float64)
    delay = index["object_delay"]
    lo, hi = (s0 + TAIL) * N - delay, s1 * N - delay  # object samples
    lo, hi = max(lo, 0), min(hi, len(pcm))
    pcm[lo:hi] = local[lo + delay - s0 * N:hi + delay - s0 * N]
    return pcm


def check_tap(index: dict) -> None:
    """A tap whose decode used another history than the printed one cannot
    be modelled from its matrices as they are."""
    if index.get("first_frame") != "printed":
        raise Unmodelled("the tap's first frame is not the printed one")
    if index.get("splice_mute") or index.get("reset_banks"):
        raise Unmodelled("the tap was made with splice_mute or reset_banks")
    # a dump from before round 8 names neither rule and ran the decode's
    if index.get("splice", "reset-ramp") != "reset-ramp" or index.get("gap", "ignore") != "ignore":
        raise Unmodelled("the tap was made with a splice or gap rule other than the decode's")


def last_switch(record: list, steep_reading: str) -> int | None:
    """The slot from which a steep object holds its last data point, from
    what the tap recorded of it (`[slope, num_dpoints, offset_ts_0,
    offset_ts_1]`, the offsets one-based as coded); `None` for a smooth
    one. With two data points the decode holds the history before the first
    switch and the first data point before the second, whichever is earlier
    (`oadec_joc::JocDecoder`), so the last data point is held from the later
    of the two. The measured reading switches at the slot the offset names,
    the printed one a slot later (`oadec_joc::SteepReading`)."""
    slope, dpoints = record[0], record[1]
    if slope != "steep":
        return None
    offset = max(record[2:2 + dpoints])
    return offset - 1 if steep_reading == "measured" else offset


def check_event(index: dict, k: int) -> None:
    """Refuses an event at frame `k` whose candidates the tap's matrices
    cannot give: a frame from `k - 2` to `k + 1` that does not end on its
    data point (a steep switch it never reaches), an object absent from frame
    `k` or `k + 1`, a run of zeros of the counter, and a dump that does not
    say which of those it holds."""
    frames = index.get("frame_objects")
    reading = index.get("steep_reading")
    if frames is None or reading not in ("measured", "as-printed"):
        raise Unmodelled("the tap does not record the slope, the offsets and the presence "
                         "of each object in each frame (a dump from before round 8, WP1c)")
    resets = reset_frames(index)
    if k + 1 in resets or (k in resets and k - 1 in resets):
        raise Unmodelled(f"frame {k} is in a run of zeros of the sequence counter")
    objects = index["objects"]
    for f in range(k - 2, k + 2):
        if f < 0 or f >= len(frames):
            raise Unmodelled(f"frame {f} is not in the tap")
        record = frames[f]
        for o in range(objects):
            obj = record[o] if record is not None else None
            if obj is None:
                if f >= k:
                    raise Unmodelled(f"frame {f}: object {o} is not in the payload")
                continue
            switch = last_switch(obj, reading)
            if switch is not None and switch >= SLOTS:
                raise Unmodelled(f"frame {f}: object {o}'s steep switch (slot {switch}) "
                                 "is never reached, so the frame does not end on its data point")


# ---------------------------------------------------------------------------
# comparison


def snr_db(ref: np.ndarray, test: np.ndarray) -> float:
    err = float(np.sum((ref - test) ** 2))
    sig = float(np.sum(ref ** 2))
    if err == 0.0:
        return float("inf")
    if sig == 0.0:
        return float("-inf")
    return float(10.0 * np.log10(sig / err))


def compare(models: dict, dolby: np.ndarray, j: int, object_delay: int, lag: int = 0) -> dict:
    """Per model, per object, per window: the SNR against Dolby, both clipped
    to +/-1, and whether `zero` is exact zeros on either side."""
    dolby = np.clip(dolby, -1.0, 1.0)
    out = {}
    for name, pcm in models.items():
        pcm = np.clip(pcm, -1.0, 1.0)
        rows = []
        for o in range(pcm.shape[1]):
            row: dict = {"object": o}
            for wname, (a, b) in windows(object_delay, lag).items():
                lo, hi = j + a, j + b
                if hi <= lo:
                    # an empty window would compare as identical
                    raise Unmodelled(f"window {wname} [{a}, {b}) is empty")
                if lo < 0 or hi > min(len(pcm), len(dolby)):
                    continue
                ref, test = dolby[lo:hi, o], pcm[lo:hi, o]
                if wname == "zero":
                    row["zero_dolby_exact"] = bool(np.all(ref == 0.0))
                    row["zero_model_exact"] = bool(np.all(test == 0.0))
                db = snr_db(ref, test)
                row[wname] = round(db, 2) if np.isfinite(db) else ("identical" if db > 0 else "no signal")
            rows.append(row)
        out[name] = rows
    return out


def read_dolby(path: Path, channels: int, first: int, objects: int) -> np.ndarray:
    x = np.fromfile(path, dtype="<f4").astype(np.float64)
    if len(x) % channels:
        raise SystemExit(f"{path}: not a whole number of {channels}-channel samples")
    if first + objects > channels:
        raise SystemExit(f"{path}: {objects} objects from channel {first} need more channels")
    return x.reshape(-1, channels)[:, first:first + objects]


def run(tap_dir: Path, window: np.ndarray, k: int, dolby=None) -> dict:
    tap = qmf.read_tap(tap_dir)
    index = tap["index"]
    check_tap(index)
    check_event(index, k)
    resets = reset_frames(index)
    lag = index["lag"]
    frames = read_frames(tap["matrix"], lag, resets, k)
    models = {m: candidate(m, tap, window, k, frames) for m in MODELS}
    result = {
        "tap": tap_dir.name,
        "frame": k,
        "J": k * FRAME,
        "event_marked_reset": k in resets,
        "weights_assumed_smooth": {str(f): v for f, v in frames[3].items()},
        "models": list(MODELS),
        "lag": lag,
        "windows": windows(index["object_delay"], lag),
    }
    if dolby is not None:
        n = min(len(dolby), len(models["continue"]))
        result["snr_db"] = compare({m: p[:n] for m, p in models.items()}, dolby[:n],
                                   k * FRAME, index["object_delay"], lag)
    return result


def main() -> int:
    ap = argparse.ArgumentParser(description=(__doc__ or "").split("\n\n")[0])
    ap.add_argument("--tables", type=Path, required=True, help="ts_103420_tables.c or the zip around it")
    ap.add_argument("--tap", type=Path, required=True, help="a dump of examples/joc_tap.rs, every switch off")
    ap.add_argument("--frame", type=int, required=True, help="the frame of the event (seq 0, or after the gap)")
    ap.add_argument("--dolby", type=Path, help="interleaved float32 objects of the other decoder")
    ap.add_argument("--dolby-channels", type=int, default=16)
    ap.add_argument("--dolby-first", type=int, default=1, help="channel of object 0")
    ap.add_argument("--out", type=Path)
    args = ap.parse_args()
    window = qmf.read_window(args.tables)
    dolby = None
    if args.dolby:
        index = json.loads((args.tap / "index.json").read_text(encoding="utf-8"))
        dolby = read_dolby(args.dolby, args.dolby_channels, args.dolby_first, index["objects"])
    try:
        result = run(args.tap, window, args.frame, dolby)
    except Unmodelled as e:
        print(f"joc_discontinuity: {e}", file=sys.stderr)
        return 1
    text = json.dumps(result, indent=1)
    if args.out:
        args.out.write_text(text + "\n", encoding="utf-8")
    else:
        print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())

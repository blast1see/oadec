"""Self-tests of `tools/joc_discontinuity.py`, on a tap made here: two
objects over three downmix channels, matrices that move from every frame to
the next, a splice of the sequence counter at frame 4 that the decode marks
and ramps from zero, a random downmix and a window of the right length. No
ETSI table, no stream and no Dolby output is needed.

    python tools/test_joc_discontinuity.py

The expected matrices are written from the data points the tap is made of,
with clause 6.6.5's smooth interpolation restated here, never read back from
the tool. The one that matters most is the frame after a muted one under
`mute-forget` (H-B1): it ramps from zero to the frame's own data point, and
ramping the matrices the decode interpolated from the muted frame instead
-- the error of the round 8 research script, `hb2_m72d.py:135` -- gives
other numbers on this tap, which `test_the_self_test_catches_ramping_the_interpolated_frame`
holds the test against.
"""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import joc_discontinuity as jd  # noqa: E402

SLOTS = jd.SLOTS
N = jd.N
OBJ, CH = 2, 3
FRAMES = 9
K = 4  # the frame whose counter restarts
DELAY = 1473  # the object delay of the decode
RNG = np.random.default_rng(20261201)
# data points: [frame, obj, ch, sb], every frame different from the last
DQ = RNG.uniform(-2.0, 2.0, size=(FRAMES, OBJ, CH, N))
# one object holds still from frame 6 to 7, so its weights cannot be read
DQ[7, 1] = DQ[6, 1]
# any window will do for the candidates; the one property of the prototype
# the zero run rests on is kept: its first tap is zero (QWIN[0] = 0)
WINDOW = np.sin(np.pi * np.arange(640) / 640) / 8.0
assert WINDOW[0] == 0.0 and WINDOW[-1] != 0.0
TOTAL = SLOTS * FRAMES + 2 * jd.TAIL  # slots, the last frame held


def ramp() -> np.ndarray:
    return (np.arange(SLOTS) + 1.0) / SLOTS


def smooth(prev, dq) -> np.ndarray:
    """Clause 6.6.5, smooth, one data point: `[ts, obj, ch, sb]`."""
    return prev[None] + ramp()[:, None, None, None] * (dq - prev)[None]


def decode_matrices(lag: int = 0) -> np.ndarray:
    """The applied matrices of the decode: the history zero before frame 0
    and at the splice in frame K, the data point before otherwise; after the
    last frame the last data point holds. With a lag, slot `t` meets the
    interpolated matrix of slot `t - lag`, and the first `lag` slots the zero
    history."""
    m = np.empty((TOTAL, OBJ, CH, N))
    for f in range(FRAMES):
        prev = np.zeros((OBJ, CH, N)) if f in (0, K) else DQ[f - 1]
        m[SLOTS * f:SLOTS * (f + 1)] = smooth(prev, DQ[f])
    m[SLOTS * FRAMES:] = DQ[-1]
    return held_back(m, lag)


def held_back(x: np.ndarray, slots: int) -> np.ndarray:
    """`x` (`[slot, ...]`) held back by `slots`, zeros before it."""
    if not slots:
        return x
    return np.concatenate([np.zeros((slots,) + x.shape[1:], dtype=x.dtype), x[:-slots]])


MATRIX = decode_matrices()
DOWNMIX = RNG.normal(size=(TOTAL, CH, N)) + 1j * RNG.normal(size=(TOTAL, CH, N))


def full_decode(matrix: np.ndarray, downmix=DOWNMIX, delay: int = DELAY) -> np.ndarray:
    """`[sample, obj]`: every object through a synthesis bank from slot 0,
    the delay dropped, as the decode gives `pcm_objects`."""
    q = np.einsum("tocs,tcs->tos", matrix, downmix)
    out = jd.synthesised(q, WINDOW)
    return out[delay:]


def smooth_one_point() -> list:
    """What the tap records of an object coded smooth with one data point."""
    return ["smooth", 1, 0, 0]


def tap(lag: int = 0, low_fir: bool = False) -> dict:
    """The dump of a decode whose matrices are held back by `lag` slots.
    Without `low_fir` that is `--joc-lag`: the matrices alone move. With it,
    the decode of a longer `--joc-low-fir`, whose operator reaches `lag`
    slots further: the downmix is held back by `lag` slots more, the object
    delay is `64 lag` samples more, and the matrices follow by the lag the
    flag sets by default (`eac3_objects::JocOverrides::default_lag`), so the
    objects are those of the decode without it."""
    delay = DELAY + N * lag if low_fir else DELAY
    downmix = held_back(DOWNMIX, lag) if low_fir else DOWNMIX
    slots = [[t // SLOTS, t % SLOTS, 0, t == SLOTS * K, t >= SLOTS * FRAMES, 1.0, 1.0]
             for t in range(TOTAL)]
    index = {"lag": lag, "object_delay": delay, "channels": CH, "objects": OBJ,
             "first_frame": "printed", "splice": "reset-ramp", "gap": "ignore",
             "reset_banks": False, "steep_reading": "measured",
             "frame_object_fields": ["slope", "num_dpoints", "offset_ts_0", "offset_ts_1"],
             "frame_objects": [[smooth_one_point() for _ in range(OBJ)] for _ in range(FRAMES)],
             "slots": slots}
    matrix = decode_matrices(lag)
    return {
        "index": index,
        "matrix": matrix,
        "downmix": np.stack([downmix.real, downmix.imag], axis=-1),
        "pcm_objects": full_decode(matrix, downmix, delay),
    }


def write_dump(t: dict, d: Path) -> None:
    """`t` as `examples/joc_tap.rs` writes a dump into `d`."""
    idx = dict(t["index"], what="synthetic", core_channels=["L"])
    (d / "index.json").write_text(json.dumps(idx), encoding="utf-8")
    t["matrix"].astype("<f8").tofile(d / "matrix.f64")
    t["downmix"].astype("<f8").tofile(d / "downmix.f64")
    np.zeros((TOTAL, OBJ, N, 2)).astype("<f8").tofile(d / "objects.f64")
    t["pcm_objects"].astype("<f8").tofile(d / "pcm_objects.f64")
    np.zeros((len(t["pcm_objects"]), 1)).astype("<f8").tofile(d / "pcm_core.f64")


def with_object(index: dict, frame: int, obj: int, record) -> dict:
    """`index` with what the tap recorded of object `obj` in `frame`
    replaced by `record` (`None`: not in the payload)."""
    frames = [list(f) for f in index["frame_objects"]]
    frames[frame][obj] = record
    return {**index, "frame_objects": frames}


def with_reset(index: dict, frame: int) -> dict:
    """`index` with `frame` marked as following a splice."""
    slots = [list(s) for s in index["slots"]]
    slots[SLOTS * frame][3] = True
    return {**index, "slots": slots}


def expected_frames(model: str) -> tuple:
    """Frames K and K + 1 of each candidate, from the data points."""
    zero = np.zeros((OBJ, CH, N))
    after = smooth(DQ[K], DQ[K + 1])
    shape = (SLOTS, OBJ, CH, N)
    table = {
        "continue": (smooth(DQ[K - 1], DQ[K]), after),
        "reset-ramp": (smooth(zero, DQ[K]), after),
        "own-matrix": (np.broadcast_to(DQ[K], shape), after),
        "hold": (np.broadcast_to(DQ[K - 1], shape), after),
        "envelope": (ramp()[:, None, None, None] * smooth(DQ[K - 1], DQ[K]), after),
        "mute-keep-own": (np.zeros(shape), after),
        "mute-forget": (np.zeros(shape), smooth(zero, DQ[K + 1])),
    }
    return table[model]


def h_b1_frame_after(model_frames) -> np.ndarray:
    """Frame K + 1 of `mute-forget` as `model_frames` makes it from what the
    tool reads off the tap."""
    dq, w, m_tap, _ = jd.read_frames(MATRIX, 0, {0, K}, K)
    return model_frames("mute-forget", dq, w, m_tap, K)[1]


def assert_h_b1(model_frames) -> None:
    """The frame after the mute under H-B1 ramps from zero to that frame's
    own data point."""
    got = h_b1_frame_after(model_frames)
    want = smooth(np.zeros((OBJ, CH, N)), DQ[K + 1])
    err = float(np.max(np.abs(got - want)))
    assert err < 1e-12, f"H-B1, frame K + 1: off by {err}"


class Candidates(unittest.TestCase):
    def test_the_tap_moves_from_frame_to_frame(self):
        """The trap is armed: the frame after the splice is not its data
        point times a constant, so a second ramp of it is not the right
        one."""
        frame_after = MATRIX[SLOTS * (K + 1):SLOTS * (K + 2)]
        self.assertGreater(float(np.max(np.abs(frame_after - DQ[K + 1][None]))), 0.5)
        wrong = ramp()[:, None, None, None] * frame_after
        right = smooth(np.zeros((OBJ, CH, N)), DQ[K + 1])
        self.assertGreater(float(np.max(np.abs(wrong - right))), 0.1)

    def test_h_b1_ramps_the_frames_own_data_point(self):
        assert_h_b1(jd.model_frames)

    def test_the_self_test_catches_ramping_the_interpolated_frame(self):
        """`hb2_m72d.py:135` as a candidate: frame K + 1 of H-B1 as the
        interpolated matrices of the decode, ramped again. The check above
        must refuse it."""
        def research_script(model, dq, w, m_tap, k):
            if model == "mute-forget":
                return np.zeros_like(m_tap[k]), ramp()[:, None, None, None] * m_tap[k + 1]
            return jd.model_frames(model, dq, w, m_tap, k)
        with self.assertRaises(AssertionError):
            assert_h_b1(research_script)

    def test_every_candidate_is_its_rule(self):
        dq, w, m_tap, assumed = jd.read_frames(MATRIX, 0, {0, K}, K)
        self.assertEqual(assumed, {K - 1: [], K: [], K + 1: []})
        for model in jd.MODELS:
            got = jd.model_frames(model, dq, w, m_tap, K)
            for name, g, e in zip(("K", "K + 1"), got, expected_frames(model)):
                err = float(np.max(np.abs(g - e)))
                self.assertLess(err, 1e-12, f"{model}, frame {name}: off by {err}")

    def test_weights_are_read_off_the_decode_and_assumed_only_where_they_cannot_be(self):
        prev, dq = DQ[K], DQ[K + 1]
        w, assumed = jd.frame_weights(MATRIX[SLOTS * (K + 1):SLOTS * (K + 2)], prev, dq)
        self.assertEqual(assumed, [])
        self.assertLess(float(np.max(np.abs(w - ramp()[:, None]))), 1e-12)
        # steep: the history up to slot 6, the data point from there
        steep = np.where((np.arange(SLOTS) < 6)[:, None, None, None], prev[None], dq[None])
        w, _ = jd.frame_weights(steep, prev, dq)
        self.assertTrue(np.array_equal(np.round(w[:, 0], 12), (np.arange(SLOTS) >= 6) * 1.0))
        # an object that holds still: its weights cannot be read and are assumed
        w, assumed = jd.frame_weights(MATRIX[SLOTS * 7:SLOTS * 8], DQ[6], DQ[7])
        self.assertEqual(assumed, [1])

    def test_only_a_tap_of_the_decodes_rules_is_modelled(self):
        base = tap()["index"]
        jd.check_tap(base)
        old = {k: v for k, v in base.items() if k not in ("splice", "gap")}
        jd.check_tap(old)  # a dump from before round 8 ran the decode's rules
        for key, value in [("first_frame", "own-matrix"), ("splice", "mute-keep-own"),
                           ("gap", "reset-ramp"), ("splice_mute", True), ("reset_banks", True)]:
            with self.assertRaises(jd.Unmodelled, msg=f"{key} {value}"):
                jd.check_tap({**base, key: value})

    def test_two_data_points_are_refused(self):
        prev, dq = DQ[K], DQ[K + 1]
        two = np.concatenate([smooth(prev, DQ[2])[: SLOTS // 2], smooth(DQ[2], dq)[SLOTS // 2:]])
        with self.assertRaises(jd.Unmodelled):
            jd.frame_weights(two, prev, dq)


class Events(unittest.TestCase):
    """Where a candidate cannot be built from the tap's matrices, the tool
    says so instead of building a wrong one: each case on its own."""

    def test_the_tap_as_made_is_modelled(self):
        jd.check_event(tap()["index"], K)

    def test_a_steep_switch_the_frame_never_reaches_is_refused(self):
        """Steep, `joc_offset_ts` 25: under the measured reading the switch
        is slot 24, so the frame holds its history in every slot and its
        last slot is not its data point. Every frame whose last slot the
        tool reads as a data point, `K - 2` to `K + 1`, is refused; 24, the
        switch at slot 23, is not."""
        base = tap()["index"]
        for f in range(K - 2, K + 2):
            with self.assertRaises(jd.Unmodelled, msg=f"frame {f}"):
                jd.check_event(with_object(base, f, 1, ["steep", 1, 25, 0]), K)
        jd.check_event(with_object(base, K, 1, ["steep", 1, 24, 0]), K)
        # the second of two data points is the one the frame ends on
        with self.assertRaises(jd.Unmodelled):
            jd.check_event(with_object(base, K, 1, ["steep", 2, 3, 25]), K)
        jd.check_event(with_object(base, K, 1, ["steep", 2, 24, 3]), K)
        # as printed, the switch is one slot later
        with self.assertRaises(jd.Unmodelled):
            jd.check_event(with_object({**base, "steep_reading": "as-printed"},
                                       K, 1, ["steep", 1, 24, 0]), K)

    def test_a_first_switch_the_frame_never_reaches_is_refused(self):
        """Finding F2 of the round 8 review: two data points, steep, the
        first offset 25 and the second 10. The decode holds the history
        before the first switch and the first data point before the second,
        so a first switch at slot 24 leaves the frame on its history in
        every slot however early the second is: its last slot is no data
        point of it, and every frame from `K - 2` to `K + 1` is refused."""
        base = tap()["index"]
        for f in range(K - 2, K + 2):
            with self.assertRaises(jd.Unmodelled, msg=f"frame {f}"):
                jd.check_event(with_object(base, f, 1, ["steep", 2, 25, 10]), K)
        # as printed, a first offset of 24 switches at slot 24 too
        with self.assertRaises(jd.Unmodelled):
            jd.check_event(with_object({**base, "steep_reading": "as-printed"},
                                       K, 1, ["steep", 2, 24, 10]), K)
        jd.check_event(with_object(base, K, 1, ["steep", 2, 24, 10]), K)

    def test_an_object_absent_from_the_frames_rebuilt_is_refused(self):
        """`b_joc_obj_present` 0 in frame `K` or `K + 1`, the two frames
        the candidates rebuild: the decode held the history there, which no
        candidate's data point is. Before them the held history is the one
        the frame after starts from, and the tool reads it as it is."""
        base = tap()["index"]
        for f in (K, K + 1):
            with self.assertRaises(jd.Unmodelled, msg=f"frame {f}"):
                jd.check_event(with_object(base, f, 0, None), K)
        frames: list = [list(f) for f in base["frame_objects"]]
        frames[K] = None  # a frame without a JOC payload
        with self.assertRaises(jd.Unmodelled):
            jd.check_event({**base, "frame_objects": frames}, K)
        jd.check_event(with_object(base, K - 1, 0, None), K)

    def test_a_dump_that_does_not_record_the_frames_is_refused(self):
        """A dump from before the tap recorded the slope, the offsets and
        the presence of each object: nothing is guessed."""
        base = tap()["index"]
        for key in ("frame_objects", "steep_reading"):
            with self.assertRaises(jd.Unmodelled, msg=key):
                jd.check_event({k: v for k, v in base.items() if k != key}, K)

    def test_a_run_of_zeros_is_refused(self):
        """A zero of the counter in frame `K + 1` too, or in `K - 1` as well
        as `K`: a run, not one event."""
        base = tap()["index"]
        with self.assertRaises(jd.Unmodelled):
            jd.check_event(with_reset(base, K + 1), K)
        with self.assertRaises(jd.Unmodelled):
            jd.check_event(with_reset(base, K - 1), K)
        # a reset two frames before the event is one event of its own
        jd.check_event(with_reset(base, K - 2), K)

    def test_run_refuses_what_check_event_refuses(self):
        t = tap()
        t["index"] = with_object(t["index"], K, 1, ["steep", 1, 25, 0])
        with tempfile.TemporaryDirectory() as d:
            write_dump(t, Path(d))
            with self.assertRaises(jd.Unmodelled):
                jd.run(Path(d), WINDOW, K)


class Lag(unittest.TestCase):
    """A dump with the matrices held back by `lag` slots: frame `f`'s
    matrices meet slots `24 f + lag` on, so everything the event reaches,
    windows included, moves `64 lag` samples later."""

    LAG = 2

    def test_the_windows_move_with_the_lag(self):
        at0, moved = jd.windows(DELAY), jd.windows(DELAY, self.LAG)
        for name, (a, b) in at0.items():
            self.assertEqual(moved[name], (a + N * self.LAG, b + N * self.LAG), name)

    def test_a_muted_frame_leaves_its_zeros_where_the_lag_puts_them(self):
        j = K * jd.FRAME
        a, b = jd.windows(DELAY, self.LAG)["zero"]
        self.assertEqual((a, b), (-897 + N * self.LAG, 64 + N * self.LAG))
        for model in ("mute-keep-own", "mute-forget"):
            x = jd.candidate(model, tap(self.LAG), WINDOW, K)
            self.assertTrue(np.all(x[j + a:j + b] == 0.0), model)
            self.assertTrue(np.all(x[j + a - 1] != 0.0) and np.all(x[j + b] != 0.0), model)

    def test_end_to_end_with_a_lag(self):
        t = tap(self.LAG)
        reference = jd.candidate("mute-keep-own", t, WINDOW, K)
        with tempfile.TemporaryDirectory() as d:
            write_dump(t, Path(d))
            result = jd.run(Path(d), WINDOW, K, reference)
        self.assertEqual(tuple(result["windows"]["zero"]), (-897 + N * self.LAG, 64 + N * self.LAG))
        for o in range(OBJ):
            keep = result["snr_db"]["mute-keep-own"][o]
            self.assertTrue(keep["zero_dolby_exact"] and keep["zero_model_exact"], o)
            self.assertEqual(keep["B_first"], "identical")


class LowFir(unittest.TestCase):
    """Finding F1 of the round 8 review: the lag a longer `--joc-low-fir`
    sets by default holds the matrices back by as much as the operator holds
    the downmix back, and the object delay grows by the same, so the objects
    and every window are where they are without the flag. Held back as far
    as 41 taps and beyond hold them (`lag` 10 and more), the windows must
    neither move nor turn over: an empty window compares as "identical" for
    every candidate."""

    LAGS = (2, 10, 12)

    def test_the_objects_do_not_move(self):
        plain = tap()["pcm_objects"]
        for lag in self.LAGS:
            longer = tap(lag, low_fir=True)["pcm_objects"]
            self.assertTrue(np.array_equal(longer, plain[:len(longer)]), lag)

    def test_the_windows_do_not_move(self):
        for lag in self.LAGS:
            self.assertEqual(jd.windows(DELAY + N * lag, lag), jd.windows(DELAY), lag)

    def test_no_window_is_ever_empty(self):
        for lag in range(40):
            for delay in (DELAY, DELAY + N * lag):
                for name, (a, b) in jd.windows(delay, lag).items():
                    self.assertLess(a, b, f"lag {lag}, delay {delay}: {name}")

    def test_a_delay_of_no_whole_slot_is_refused(self):
        """An object delay the decode cannot have -- not that of the
        operator of ten slots and some whole slots more -- says nothing
        about where the matrices meet the samples."""
        with self.assertRaises(jd.Unmodelled):
            jd.windows(DELAY + N // 2)

    def test_end_to_end_as_without_the_flag(self):
        """The same reference, the dump of the decode without the flag and
        that of a decode with a longer `--joc-low-fir` (lag 10): every
        candidate compares the same, and before the event the candidates
        that leave frame `K` other than the reference's are not called
        "identical"."""
        reference = jd.candidate("mute-keep-own", tap(), WINDOW, K)
        results = {}
        for lag in (0, 10):
            with tempfile.TemporaryDirectory() as d:
                write_dump(tap(lag, low_fir=lag > 0), Path(d))
                results[lag] = jd.run(Path(d), WINDOW, K, reference)
        self.assertEqual(results[10]["windows"], results[0]["windows"])
        self.assertEqual(results[10]["snr_db"], results[0]["snr_db"])
        for o in range(OBJ):
            for model in ("continue", "own-matrix", "hold", "envelope"):
                row = results[10]["snr_db"][model][o]
                self.assertIsInstance(row["A_last"], float, f"{model}, object {o}: {row}")
                self.assertLess(row["A_last"], 120.0, f"{model}, object {o}")

    def test_an_empty_window_is_refused_not_identical(self):
        """Whatever window comes to nothing is refused by the comparison,
        never reported as identical."""
        empty = dict(jd.windows(DELAY), A_last=(-896, -897))
        model = np.zeros((K * jd.FRAME + 2 * jd.FRAME, 1))
        with mock.patch.object(jd, "windows", lambda *_: empty):
            with self.assertRaises(jd.Unmodelled):
                jd.compare({"m": model}, model + 0.5, K * jd.FRAME, DELAY)


class Clipping(unittest.TestCase):
    """Both sides are clipped to +/-1 before any comparison (round 8 plan):
    a model and a reference that differ only beyond full scale compare as
    the same, whichever side goes beyond it."""

    def test_each_side_is_clipped(self):
        j = K * jd.FRAME
        base = np.full((j + 2 * jd.FRAME, 1), 0.5)
        over = base.copy()
        over[j - 600:j + 600] = 1.75  # through every window around J
        clipped = base.copy()
        clipped[j - 600:j + 600] = 1.0
        for name, model, dolby in (("the model", over, clipped), ("the reference", clipped, over)):
            rows = jd.compare({"m": model}, dolby, j, DELAY)["m"][0]
            for w in ("A_last", "zero", "B_first", "frame_k_minus_1", "frame_k"):
                self.assertEqual(rows[w], "identical", f"{name} beyond full scale, {w}")


class Objects(unittest.TestCase):
    def test_each_candidate_is_the_decode_of_its_matrices(self):
        """The candidate's samples are those of a decode from slot 0 with the
        candidate's matrices, everywhere, not only where it synthesises
        again."""
        t = tap()
        for model in jd.MODELS:
            mk, mk1 = expected_frames(model)
            m = MATRIX.copy()
            m[SLOTS * K:SLOTS * (K + 1)] = mk
            m[SLOTS * (K + 1):SLOTS * (K + 2)] = mk1
            want = full_decode(m)
            got = jd.candidate(model, t, WINDOW, K)
            err = float(np.max(np.abs(got - want)))
            self.assertLess(err, 1e-11, f"{model}: off by {err}")

    def test_a_muted_frame_leaves_exact_zeros_where_nothing_else_reaches(self):
        j = K * jd.FRAME
        a, b = jd.windows(DELAY)["zero"]
        self.assertEqual((a, b), (-897, 64))
        for model in ("mute-keep-own", "mute-forget"):
            x = jd.candidate(model, tap(), WINDOW, K)
            self.assertTrue(np.all(x[j + a:j + b] == 0.0), model)
            self.assertTrue(np.all(x[j + a - 1] != 0.0) and np.all(x[j + b] != 0.0), model)

    def test_against_a_decoder_that_mutes_and_keeps_its_matrix(self):
        """Run end to end on a dump written to disk: a reference made with
        H-A1 is matched by H-A1 and by nothing else in the first frame after
        the splice."""
        t = tap()
        reference = jd.candidate("mute-keep-own", t, WINDOW, K).astype(np.float32)
        with tempfile.TemporaryDirectory() as d:
            write_dump(t, Path(d))
            result = jd.run(Path(d), WINDOW, K, reference.astype(np.float64))
        rows = result["snr_db"]
        self.assertTrue(result["event_marked_reset"])
        for o in range(OBJ):
            keep = rows["mute-keep-own"][o]
            self.assertTrue(keep["zero_dolby_exact"] and keep["zero_model_exact"])
            self.assertGreater(keep["B_first"], 120.0)
            self.assertGreater(keep["A_last"], 120.0)
            for other in ("continue", "reset-ramp", "own-matrix", "hold", "envelope", "mute-forget"):
                self.assertLess(rows[other][o]["B_first"] if other == "mute-forget"
                                else rows[other][o]["frame_k"], 40.0, f"{other}, object {o}")


if __name__ == "__main__":
    unittest.main()

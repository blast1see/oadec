"""Hand calculations, independent transform checks, coverage and JSONL replay."""
from fractions import Fraction as F
import json
import math
from pathlib import Path
import random
import sys
import unittest

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
import aht


class HandCases(unittest.TestCase):
    def test_coupling_or(self):
        out = aht.eligibility(1, [[3, 1]]+[[0, 0]]*4+[[0, 2]], [1]+[0]*5,
                              [1]*6, [1, 0, 0, 1, 0, 0], [2, 0, 0, 0, 1, 0])
        self.assertEqual(out, dict(ncplblks=6, ncplregs=3, nchregs=[1, 2], nlferegs=1,
                                   fields=["chahtinu[0]", "lfeahtinu"], bits=2))

    def test_address(self):
        # Constant PSD 3072, fast gain 128, no knee, delta or SNR adjustment.
        args = dict(kind="lfe", first=0, last=6, exp=[0]*7, fscod=0, sdcycod=0,
                    fdcycod=0, sgaincod=0, dbpbcod=0, floorcod=7,
                    csnroffst=15, fsnroffst=0, fgaincod=0)
        r = aht.bit_allocation(**args)
        for field, value in (("psd", 3072), ("mask_final", 2944),
                             ("address", 4), ("bap", 1), ("hebap", 4)):
            self.assertEqual(r[field], [value]*7)
        args.update(csnroffst=0, block_fine=[0])
        self.assertEqual(aht.bit_allocation(**args)["hebap"], [0]*7)

    def test_gains(self):
        # Skip 111. Mode 11. 00101 -> 0,1,2. 11010 -> 2,2,2.
        r = aht.side_info(bytes.fromhex("f974"), 3, [8, 17, 9, 16, 0, 10], 37)
        self.assertEqual(r["gaqbin"], [1, -1, 1, 1, 0, 1])
        self.assertEqual(r["gain_bins"], [37, 39, 40, 42])
        self.assertEqual(r["gains"], [1, 1, 2, 4, None, 4])
        self.assertEqual(r["padding"], [4, 4])
        self.assertEqual((r["gaqsections"], r["end_bit"]), (2, 15))
        r = aht.side_info(b"\xfe", 0, [8, 9, 10])
        self.assertEqual(r["digits"], [3, 1, 1])
        self.assertEqual(r["gains"], [None, 2, 2])
        self.assertEqual(aht.side_info(b"\x60", 0, [8, 12])["gains"], [2, 1])
        self.assertEqual(aht.side_info(b"\xa0", 0, [8, 12])["gains"], [4, 1])

    def test_zero_and_vq(self):
        # The last two bits are 01, table E.3.1 row 1.
        r = aht.mantissas(b"\x01", 6, [0, 1], [3, 1], 0, [None, None],
                          dithflag=[1, 0, 0, 0, 0, 0], dither=["-1/2"])
        zero, vq = r["bins"]
        self.assertEqual(zero["end_bit"], 6)
        self.assertEqual(zero["pre"][0]["scaled"], F(-1, 16))
        self.assertEqual(vq["pre"][0]["value"], F(-5702, 32768))
        self.assertEqual(vq["pre"][5]["scaled"], F(849, 65536))
        self.assertEqual(vq["bits"], 2)

    def test_scalar(self):
        # 000 001 011 100 101 111 then 11. Q15 factor 32768+4681.
        r = aht.mantissas(bytes.fromhex("05cbf0"), 0, [8, 1], [0, 0], 0, [1, None])
        v = F(37449, 131072)
        self.assertEqual([x["value"] for x in r["bins"][0]["pre"]], [0, v, 3*v, None, -3*v, -v])
        self.assertEqual(r["bins"][1]["pre"][0]["code"], 3)
        self.assertEqual(r["end_bit"], 20)

    def test_gain_two(self):
        # 11 00 01 10|00 10|11 10|10. Negative large b = -5461/32768.
        r = aht.mantissas(bytes.fromhex("c62e80"), 0, [8], [0], 1, [2])
        self.assertEqual([x["value"] for x in r["bins"][0]["pre"]],
                         [F(-1, 4), 0, F(1, 4), F(1, 2), F(-32767, 65536), F(-27306, 32768)])
        self.assertEqual(r["bits"], 18)

    def test_gain_four(self):
        # 0 1|000 1|100 1|111 1|011 0. One-bit small quantizer has only zero.
        args = (bytes.fromhex("467d80"), 0, [8], [0], 2, [4])
        r = aht.mantissas(*args)
        self.assertEqual([x["value"] for x in r["bins"][0]["pre"]],
                         [0, F(1, 4), F(-29257, 32768), F(-32767, 131072),
                          F(117029, 131072), 0])
        self.assertEqual([x["value"] for x in aht.mantissas(*args, exact_steps=True)["bins"][0]["pre"]],
                         [0, F(1, 4), F(-25, 28), F(-1, 4), F(25, 28), 0])

    def test_frame(self):
        # Code 17 -> digits 1,2,2. The intervening AHT channel takes
        # only the two mode bits plus a three-bit VQ index.
        normal = dict(bap=[1]+[0]*72, exp=[0]*73)
        hybrid = dict(hebap=[2]+[0]*72, exp=[0]*73)
        blocks = [dict(fbw=[normal, hybrid if b == 0 else None, normal]) for b in range(6)]
        r = aht.frame(bytes.fromhex("8940000000"), 0, blocks, [0, 1, 0])
        self.assertEqual(r["end_bit"], 35)
        a, h, z = r["blocks"][0]["channels"]
        self.assertEqual([a["end_bit"], h["end_bit"], z["end_bit"]], [5, 10, 10])
        self.assertEqual(h["before"], {"1": [(17, 2), (17, 2)]})
        self.assertEqual(h["open_groups"], h["before"])
        self.assertEqual(z["bins"][0]["mantissa"], F(2, 3))
        self.assertEqual(r["blocks"][1]["channels"][0]["before"], {})

    def test_invalid(self):
        bad = [(aht.eligibility, (1, [[0]]*6)),
               (aht.eligibility, (1, [[1]]*6)),
               (aht.side_info, (b"", 0, [8])),
               (aht.side_info, (b"\x00", 0, [20])),
               (aht.mantissas, (b"", 0, [8], [0], 1, [2])),
               (aht.mantissas, (bytes(16), 0, [12], [0], 1, [2])),
               (aht.mantissas, (b"", 0, [0], [25], 1, [None])),
               (aht.transform, ([1]*5, 0)), (aht.transform, ([0]*6, -1))]
        for func, args in bad:
            with self.subTest(args=args), self.assertRaises(ValueError):
                func(*args)


class Transform(unittest.TestCase):
    def test_basis(self):
        for j in (0, 3):
            pre = [int(k == j) for k in range(6)]
            r = aht.transform(pre, 2)
            expected = [1]*6 if j == 0 else [1, -1, -1, 1, 1, -1]
            for c, x, sign in zip(r["C"], r["coefficients"], expected):
                self.assertAlmostEqual(c, sign)
                self.assertAlmostEqual(x, sign/4)

    def test_round_trip(self):
        rng = random.Random(366)
        for _ in range(100):
            s = [rng.uniform(-1, 1) for _ in range(6)]
            # DCT-II by definition. DC is the mean. Scale AC by sqrt(2)/6.
            pre = [sum(s)/6] + [math.fsum(x*math.cos(math.pi*(m+.5)*j/6)
                   for m, x in enumerate(s))/math.sqrt(18) for j in range(1, 6)]
            self.assertAlmostEqual(sum(v*v for v in s), 6*sum(v*v for v in pre))
            for got, want in zip(aht.transform(pre, 0)["C"], s):
                self.assertAlmostEqual(got, want, delta=4e-15)


class Corpus(unittest.TestCase):
    OPTIONS = dict(
        eligibility=("exponents_only",),
        bit_allocation=("additive_snr", "relative_delta", "byte_storage",
                        "unconditional_lowcomp", "zero_next"),
        side_info=("inactive_mode0", "reject_triplet"),
        mantissas=("raw_vq", "full_negative", "exact_steps", "zero_hebap"),
        transform=("dither_after",),
        frame=("reset_at_aht", "reject_group", "inactive_mode0", "reject_triplet", "raw_vq",
               "full_negative", "exact_steps", "zero_hebap"))

    def test_replay(self):
        def normalize(out):
            return json.loads(json.dumps(out, allow_nan=False,
                default=lambda v: f"{v.numerator}/{v.denominator}"))
        for stage, flags in self.OPTIONS.items():
            names = set()
            fn = getattr(aht, stage)
            for r in self.rows(stage):
                key = (stage, r["name"])
                self.assertEqual(stage, r["stage"])
                self.assertNotIn(key, names)
                names.add(key)
                args = r["in"]
                if "data" in args:
                    args["data"] = bytes.fromhex(args["data"])
                out = fn(**args)
                self.assertEqual(normalize(out), r["out"], key)
                alt = {}
                for flag in flags:
                    other = fn(**args, **{flag: True})
                    if other != out:
                        alt[flag] = normalize(other)
                self.assertEqual(alt, r.get("out_alt", {}), key)
            self.assertTrue(names)

    @staticmethod
    def rows(stage):
        with (ROOT/"vectors"/(stage+".jsonl")).open(encoding="utf8") as f:
            for line in f:
                yield json.loads(line)

    def test_coverage(self):
        addresses = {a for r in self.rows("bit_allocation") for a in r["out"]["address"] or []}
        self.assertEqual(addresses, set(range(64)))
        self.assertGreaterEqual(sum(r["name"].startswith("ineligible-")
                                    for r in self.rows("eligibility")), 20)
        words = {w for r in self.rows("side_info") if r["out"]["gaqmod"] == 3
                 for w in r["out"]["words"]}
        self.assertEqual(words, set(range(32)))
        books = {h: set() for h in range(1, 8)}
        modes, codes = set(), {}
        for r in self.rows("mantissas"):
            args = r["in"]
            h, g, mode = args["hebap"][0], args["gains"][0], args["gaqmod"]
            modes.add((h, mode, g))
            for item in r["out"]["bins"][0]["pre"]:
                if h in books:
                    books[h].add(item["code"])
                if h >= 8:
                    codes.setdefault((h, mode, g, item["kind"]), set()).add(item["code"])
        for h, n in enumerate((4, 8, 16, 32, 128, 256, 512), 1):
            self.assertEqual(books[h], set(range(n)))
        for h in range(20):
            for mode in range(4):
                active = (mode == 1 and 8 <= h <= 11) or (mode >= 2 and 8 <= h <= 16)
                gains = [(1,), (1, 2), (1, 4), (1, 2, 4)][mode] if active else (1,)
                for g in gains if h >= 8 else (None,):
                    self.assertIn((h, mode, g), modes)
                    if h < 8:
                        continue
                    m = h-5 if h < 18 else 14 if h == 18 else 16
                    if g == 1:
                        kinds = [("scalar", m)]
                    elif g == 2:
                        kinds = [("small", m-1), ("large", m-1)]
                    else:
                        kinds = [("small", m-2), ("large", m)]
                    for kind, n in kinds:
                        sign = 1 << (n-1)
                        required = {0, sign-1, 2*sign-1, sign, sign+1}
                        if kind == "small":
                            required.discard(sign)
                        required = {c for c in required if c < 2*sign}
                        self.assertTrue(required <= codes[h, mode, g, kind], (h, mode, g, kind))

    def test_frame_orders(self):
        for r in self.rows("frame"):
            for b, blk in enumerate(r["out"]["blocks"]):
                names = [c["channel"] for c in blk["channels"]]
                if r["name"].startswith("mixed-"):
                    self.assertEqual(names, ["ch0", "ch1", "cpl", "ch2", "lfe"])
                self.assertEqual(blk["channels"][0]["before"], {})
                for c in blk["channels"]:
                    if c["kind"] == "aht":
                        self.assertEqual(b, 0)
                        self.assertEqual(c["before"], c["open_groups"])
                    if c["kind"] == "already_read":
                        self.assertGreater(b, 0)
                        self.assertEqual(c["start_bit"], c["end_bit"])


if __name__ == "__main__":
    unittest.main()

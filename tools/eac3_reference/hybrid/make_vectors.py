"""Regenerate the stage fixtures in a fixed order."""
from fractions import Fraction
import json
from pathlib import Path
import random
import sys

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
import aht

SEED = 1023660141
DEST = ROOT / "vectors"


def encode(v):
    if isinstance(v, Fraction):
        return f"{v.numerator}/{v.denominator}"
    if isinstance(v, bytes):
        return v.hex()
    raise TypeError(type(v))


def packed(fields, start=0):
    # Nonzero prefix and suffix expose overreads and accidental byte alignment.
    s = "1"*start
    for word, width in fields:
        assert 0 <= word < (1 << width)
        s += format(word, f"0{width}b")
    s += "1"*(-len(s) % 8)
    return int(s or "0", 2).to_bytes(len(s)//8, "big")


def write(stage, clause, cases, options=()):
    func = getattr(aht, stage)
    seen = set()
    with (DEST / (stage+".jsonl")).open("w", encoding="utf8", newline="\n") as out:
        for name, fields in cases:
            assert name not in seen
            seen.add(name)
            result = func(**fields)
            row = {"stage": stage, "name": name, "clause": clause, "in": fields, "out": result}
            variants = {}
            for key in options:
                alt = func(**fields, **{key: True})
                if alt != result:
                    variants[key] = alt
            if variants:
                row["out_alt"] = variants
            print(json.dumps(row, default=encode, separators=(",", ":"), allow_nan=False), file=out)
    print(stage, len(seen))


def strategies():
    on = [1]*6
    reuse = [1, 0, 0, 0, 0, 0]
    for code in range(32):
        yield f"frame-{code}", dict(ahte=1, frmchexpstr=[code, 0], cplinu=on,
                                    cplstre=reuse, frmcplexpstr=code)
        if code:
            yield f"ineligible-{code}", dict(ahte=0, frmchexpstr=[code, code], cplinu=on,
                cplstre=reuse, frmcplexpstr=code, lfeexpstr=on)
    for fbw in range(1, 4):
        for cpl in range(1, 4):
            yield f"all-{fbw}-{cpl}", dict(ahte=1, chexpstr=[[fbw, 1]]+[[0, 0]]*5,
                cplinu=on, cplstre=reuse, cplexpstr=[cpl]+[0]*5, lfeexpstr=reuse,
                ahtinu=[1, 0, 1, 1])
    for mask in range(32):
        row = [1]+[(mask >> b) & 1 for b in range(5)]
        yield f"explicit-{mask}", dict(ahte=1, chexpstr=[[0 if i else 3, 2*v]
            for i, v in enumerate(row)], cplinu=on, cplstre=row, cplexpstr=reuse, lfeexpstr=row)
    yield "partial", dict(ahte=1, chexpstr=[[1, 1]]*6, lfeexpstr=reuse,
        cplinu=[0, 1, 1, 0, 1, 1], cplstre=[1, 1, 0, 1, 1, 0],
        cplexpstr=[None, 2, 0, None, 3, 0])
    for code, nb in enumerate((1, 2, 3, 6)):
        yield f"off-{nb}", dict(ahte=0, numblkscod=code, chexpstr=[[1]]+[[0]]*(nb-1))


def allocations():
    rng = random.Random(SEED)
    covered = set()
    for i in range(100):
        kind, first, last = (("fbw", 0, 252), ("lfe", 0, 6), ("cpl", 37, 192),
                             ("ecpl", 13, 180))[i % 4]
        args = dict(kind=kind, first=first, last=last, exp=[rng.randrange(25)
                    for _ in range(last-first+1)], fscod=i%3, sdcycod=i%4,
                    fdcycod=rng.randrange(4), sgaincod=rng.randrange(4),
                    dbpbcod=rng.randrange(4), floorcod=rng.randrange(8),
                    csnroffst=0 if i < 4 else rng.randrange(10, 50),
                    fsnroffst=0 if i < 80 else rng.randrange(16), fgaincod=i%8)
        if first:
            args.update(cplfleak=i%8, cplsleak=(i+1)%8)
            if i%3 == 0:
                args.update(deltbae=1, deltnseg=0, deltoffst=[1], deltlen=[7], deltba=[6])
        if i < 4:
            args.update(block_fine=[0, 0])
        covered.update(aht.bit_allocation(**args)["address"] or [])
        yield f"{kind}-{i}", args
    assert covered == set(range(64)), sorted(set(range(64))-covered)
    yield "short-fbw", dict(kind="fbw", first=0, last=12, exp=[3, 1]*6+[1], fscod=0,
        sdcycod=0, fdcycod=0, sgaincod=0, dbpbcod=0, floorcod=7,
        csnroffst=15, fsnroffst=0, fgaincod=0)


def sides():
    for m in range(4):
        for n in range(10):
            h = [0, 7, 17, 18, 19] + [8, 13 if m < 2 else 17, 10]*4 + [8]
            h = h[:5+n//2*3+n%2]
            fields = [(m, 2)]
            if m:
                fields += ([(26-i, 5) for i in range((n+2)//3)] if m == 3
                           else [(i%2, 1) for i in range(n)])
            yield f"mode-{m}-count-{n}", dict(hebap=h, data=packed(fields, n%8),
                                               start_bit=n%8, first=37)
        for hi in (0, 1):
            fields = [(m, 2)] + ([(hi*26, 5)]*3 if m == 3 else [(hi, 1)]*(0, 4, 9)[m])
            yield f"range-{m}-{hi}", dict(hebap=list(range(20)), data=packed(fields), start_bit=0)
    for w in range(32):
        yield f"triplet-{w}", dict(hebap=[8, 0, 9, 19, 16], start_bit=3,
                                    data=packed([(3, 2), (w, 5)], 3))


def quantizers():
    rng = random.Random(SEED+4)
    for h in range(1, 8):
        width = aht.WIDTH[h]
        for i in range(1 << width):
            start = i%8
            yield f"vq-{h}-{i}", dict(data=packed([(i, width)], start), start_bit=start,
                hebap=[h], exp=[i%25], gaqmod=i%4, gains=[None])
    for mode in range(4):
        for h in range(8):
            yield f"low-{mode}-{h}", dict(data=packed([(0, aht.WIDTH[h])] if h else []),
                start_bit=0, hebap=[h], exp=[3], gaqmod=mode, gains=[None], dithflag=1,
                dither=[] if h else [Fraction(rng.randrange(-90, 91), 128) for _ in range(6)])
        for h in range(8, 20):
            allowed = (aht.GAINS[mode] if mode and h < (12 if mode == 1 else 17) else (1,))
            for gain in allowed:
                m = aht.WIDTH[h]
                small = m - (gain.bit_length()-1)
                large = m - int(gain == 2)
                def limits(n):
                    sign = 1 << (n-1)
                    return [0, sign-1, sign, sign+1, 2*sign-1, rng.randrange(2*sign)]
                for kind in (["scalar"] if gain == 1 else ["small", "large", "mixed"]):
                    words = []
                    for j, code in enumerate(limits(large)):
                        if gain == 1:
                            words.append((code, m))
                        elif kind == "large" or (kind == "mixed" and j%2):
                            words.extend([(1 << (small-1), small), (code, large)])
                        else:
                            v = limits(small)[j]
                            if v == 1 << (small-1) or v >= (1 << small):
                                v = 0
                            words.append((v, small))
                    # A trailing vector index checks recovery after undefined scalar codes.
                    words.append((3, 2))
                    start = rng.randrange(8)
                    yield f"{kind}-{mode}-{h}-{gain}", dict(data=packed(words, start),
                        start_bit=start, first=37, hebap=[h, 1], exp=[rng.randrange(25), 24],
                        gaqmod=mode, gains=[gain, None])
    yield "per-block-dither", dict(data=b"", start_bit=0, hebap=[0, 0], exp=[0, 24],
        gaqmod=0, gains=[None, None], dithflag=[1, 0, 0, 1, 1, 0],
        dither=["-1/2", "1/2", 0, "1/8", "3/8", "-3/8"])
    yield "no-dither", dict(data=b"", start_bit=0, hebap=[0], exp=[0], gaqmod=0, gains=[None])

def transforms():
    rng = random.Random(SEED+5)
    for i in range(6):
        yield f"basis-{i}", dict(pre=[int(i == j) for j in range(6)], exp=0)
    for i in range(50):
        yield f"random-{i}", dict(pre=[Fraction(rng.randrange(-32768, 32768), 32768)
                                       for _ in range(6)], exp=i%25)

    yield "zero-bin-noise", dict(pre=["-1/2", 0, 0, "1/2", "1/4", 0], exp=3, hebap=0)


def frames():
    # Coding order is ch0, ch1, cpl, ch2, lfe. The first coupled channel
    # can itself be in the already-read state.
    for mask in (1, 2, 4, 8, 16, 6, 12, 24, 30, 31):
        bits, blocks = [], []
        for b in range(6):
            slots = []
            left = [0, 0, 0]
            for i, (first, n) in enumerate(((0, 73), (0, 37), (37, 36), (0, 37), (0, 7))):
                if mask & (1 << i):
                    if b:
                        slots.append(None)
                        continue
                    rec = dict(first=first, hebap=[1, 8, 9, 16, 17]+[0]*(n-5), exp=[2]*n)
                    if i == 1:
                        rec.update(dithflag=1, dither=["1/4"]*(6*(n-5)))
                    slots.append(rec)
                    bits.extend([(3, 2), (5, 5), (2, 2)])  # gains 1,2,4 and VQ
                    bits.extend([(v, 3) for v in (0, 1, 2, 3, 5, 7)])
                    bits.extend([(4, 3), (7, 3)] + [(1, 3)]*5)
                    bits.extend([(0, 9)]*5 + [(256, 9), (1024, 11)])
                    bits.extend([(0, 12)]*6)
                else:
                    slots.append(dict(first=first, bap=[1, 2, 4]+[0]*(n-3), exp=[1]*n))
                    for j, (count, width, code) in enumerate(((3, 5, 17), (3, 7, 51), (2, 7, 100))):
                        if not left[j]:
                            bits.append((code, width))
                            left[j] = count
                        left[j] -= 1
            blocks.append(dict(fbw=[slots[0], slots[1], slots[3]], chincpl=[0, 1, 1],
                               cpl=slots[2], lfe=slots[4]))
        yield f"mixed-{mask}", dict(data=packed(bits, 3)+bytes(8), start_bit=3, blocks=blocks,
            chahtinu=[(mask >> i) & 1 for i in (0, 1, 3)], cplahtinu=mask >> 2 & 1,
            lfeahtinu=mask >> 4 & 1)
    blocks = [dict(fbw=[dict(hebap=[8]+[0]*72, exp=[0]*73) if not b else None,
                        dict(bap=[0]*73, exp=[0]*73)]) for b in range(6)]
    yield "no-coupling", dict(data=packed([(0, 2), (4, 3)]+[(1, 3)]*5), start_bit=0,
                              chahtinu=[1, 0], blocks=blocks)

    yield "undefined-gain", dict(data=packed([(3, 2), (31, 5)]), start_bit=0,
                                 chahtinu=[1, 0], blocks=blocks)
    # ECPL begins at bin 13. One partial mode-3 gain section and one
    # ordinary invalid composite word straddle the coupling payload.
    chan = dict(bap=[1]+[0]*12, exp=[1]*13)
    common = dict(first=13, hebap=[8]+[0]*35, exp=[0]*36)
    blocks = [dict(fbw=[chan, chan], chincpl=[1, 1], ecplinu=1,
                   cpl=common if b == 0 else None) for b in range(6)]
    yield "enhanced", dict(data=packed([(27, 5), (3, 2), (18, 5)]+[(0, 1)]*6+[(0, 5)]*6),
                           start_bit=0, chahtinu=[0, 0], cplahtinu=1, blocks=blocks)


def main():
    DEST.mkdir(exist_ok=True)
    write("eligibility", "E.1.2.3 E.1.3.2.2 E.2.4.2", strategies(), ("exponents_only",))
    write("bit_allocation", "E.2.4.3", allocations(),
          ("additive_snr", "relative_delta", "byte_storage", "unconditional_lowcomp", "zero_next"))
    write("side_info", "E.1.3.3.27-34 E.2.4.2 E.2.4.4.2", sides(),
          ("inactive_mode0", "reject_triplet"))
    write("mantissas", "E.2.4.4 E.3", quantizers(),
          ("raw_vq", "full_negative", "exact_steps", "zero_hebap"))
    write("transform", "E.2.4.5", transforms(), ("dither_after",))
    write("frame", "E.1.2.4 E.2.4.2 6.3.5", frames(),
          ("reset_at_aht", "reject_group", "inactive_mode0", "reject_triplet", "raw_vq", "full_negative",
           "exact_steps", "zero_hebap"))


if __name__ == "__main__":
    main()

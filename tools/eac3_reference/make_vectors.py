"""Produce deterministic JSON Lines fixtures. Run inside the assignment directory."""
import json
import random
import sys
from fractions import Fraction as F
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
import reference as r
import tables as t

SEED = 1023660141
OUT = Path("vectors")


def encode(x):
    if isinstance(x, F):
        return f"{x.numerator}/{x.denominator}"
    if isinstance(x, bytes):
        return x.hex()
    raise TypeError(type(x))


def generate(stage, cases):
    OUT.mkdir(exist_ok=True)
    names = set()
    with (OUT / (stage+".jsonl")).open("w", encoding="ascii", newline="\n") as f:
        for name, clause, fn, args, options in cases:
            assert name not in names, name
            names.add(name)
            default = fn(**args)
            row = dict(stage=stage, name=name, clause=clause, **{"in":args}, out=default)
            for key in options:
                try:
                    other = fn(**args, **{key:True})
                except ValueError as err:
                    if str(err) not in {
                            "printed_m2": ("decoded exponent",),
                            "literal_n": ("short loop n < n/8 produces no samples",),
                            "literal_notch": ("notch binindex is undefined",),
                            "phase_per_subband": ("phsflg",),
                            "absolute_default": ("phsflg","coordinate exponent")
                    }.get(key,()):
                        raise
                    other = {"error":str(err)}
                if other != default:
                    row.setdefault("out_alt", {})[key] = other
            f.write(json.dumps(row, default=encode, separators=(",", ":"), allow_nan=False)+"\n")
    print(stage, len(names), flush=True)


def ranges():
    yield "lfe", 0, 6
    for end in sorted(set(range(73,254,3)) | set(range(13,74,12))):
        yield "fbw", 0, end-1
    for kind, starts in (("cpl", range(37,218,12)), ("ecpl", map(r.ecpl_start, range(16)))):
        for first in starts:
            for end in sorted({max(73, first+12), 253, max(49, first+12)}):
                yield kind, first, end-1
    # Exercise every transmitted end code even when it is absent from the
    # shortest and longest intervals above.
    for kind,first in (("cpl",37),("ecpl",13)):
        for end in range(85,253,12):
            yield kind,first,end-1


def exponent_cases():
    for code in range(32):
        yield f"frame-{code}", "E.1.3.2.12-13", r.frame_strategy, dict(code=code), ()
    rng = random.Random(SEED)
    for i, (kind, first, last) in enumerate(ranges()):
        for s in range(1, 2 if kind == "lfe" else 4):
            n = last-first+1-int(not first)
            count = (n+3*(1 << (s-1))-1)//(3 << (s-1))
            ab = i%(13 if first else 16)
            acc = ab*(2 if first else 1)
            words = []
            for _ in range(count):
                w = 0
                for _ in range(3):
                    d = rng.randint(max(-2,-acc), min(2,24-acc))
                    acc += d
                    w = 5*w + d+2
                words.append(w)
            args = dict(kind=kind, first=first, last=last, strategy=s, absexp=ab, gexp=words)
            tag = f"{kind}-{first}-{last}-{s}"
            yield tag, "6.1.3", r.exponents, args, ("printed_m2",)
            if s == 1:
                reuse = dict(kind=kind, first=first, last=last, strategy=0,
                             previous=r.exponents(**args)["exp"])
                yield tag+"-reuse", "6.1.3", r.exponents, reuse, ()
    for absolute in range(16):
        yield f"lfe-absolute-{absolute}", "6.1.3", r.exponents, dict(
            kind="lfe", first=0, last=6, strategy=1, absexp=absolute, gexp=[62,62]), ("printed_m2",)
    for w in range(125):
        yield f"word-{w}", "6.1.3", r.exponents, dict(
            kind="lfe", first=0, last=6, strategy=1, absexp=8, gexp=[w,62]), ("printed_m2",)


def allocation_cases():
    rng = random.Random(SEED+1)
    opts = ("additive_snr", "relative_delta", "byte_storage", "unconditional_lowcomp", "zero_next")
    all_ranges = list(ranges())
    for i in range(len(all_ranges)+400):
        fixed = i < len(all_ranges)
        kind, first, last = all_ranges[i] if fixed else rng.choice(all_ranges)
        def draw(n):
            return i%n if fixed else rng.randrange(n)
        args = dict(kind=kind, first=first, last=last, deltbae=2,
                    exp=[rng.randrange(25) for _ in range(last-first+1)],
                    fscod=draw(3), sdcycod=draw(4), fdcycod=draw(4),
                    sgaincod=draw(4), dbpbcod=draw(4), floorcod=draw(8),
                    csnroffst=draw(64), fsnroffst=draw(16), fgaincod=draw(8))
        if first:
            args.update(cplfleak=draw(8), cplsleak=draw(8))
        args["block_fine"] = [args["fsnroffst"], rng.randrange(16)]
        if kind != "lfe" and draw(3) != 2:
            count = draw(8)+1
            offsets, lengths = [], []
            left = 50
            for j in range(count):
                skip = rng.randrange(min(left,31)+1) if not j else rng.randrange(min(left,3)+1)
                length = rng.randrange(min(15,left-skip)+1)
                offsets.append(skip)
                lengths.append(length)
                left -= skip+length
            args.update(deltbae=draw(2), deltnseg=count-1, deltoffst=offsets,
                        deltlen=lengths, deltba=[rng.randrange(8) for _ in offsets])
        yield f"{kind}-{i}", "6.2.2", r.bit_allocation, args, opts

    base = dict(kind="fbw", first=0, last=252, exp=[10]*253, fscod=0,
                sdcycod=0, fdcycod=0, sgaincod=0, dbpbcod=0, floorcod=7,
                csnroffst=15, fsnroffst=0, fgaincod=0)
    for count in range(1,9):
        yield f"segments-{count}", "6.2.2.6", r.bit_allocation, dict(
            base, deltbae=1, deltnseg=count-1, deltoffst=[1]*count, deltlen=[2]*count,
            deltba=list(range(count))), opts
    for j in range(32):
        yield f"delta-{j}", "6.2.2.6", r.bit_allocation, dict(base, deltbae=1,
            deltnseg=0, deltoffst=[j], deltlen=[j%16], deltba=[j%8]), opts
    for j in range(3):
        yield f"threshold-{j}", "6.2.2.5", r.bit_allocation, dict(base, fscod=j, exp=[24]*253), opts
    for j in range(2):
        yield f"special-{j}", "6.2.2.1", r.bit_allocation, dict(base, csnroffst=0,
            block_fine=[0,j,0,0]), opts
    for j in range(64):
        yield f"snr-{j}", "6.2.2.1", r.bit_allocation, dict(base, csnroffst=j, block_fine=[0,1]), opts


def packed(words, offset):
    bits = "1"*offset + "".join(f"{w:0{t.BITS[b]}b}" for b,w in words)
    bits += "0"*(-len(bits)%8)
    return int(bits or "0", 2).to_bytes(len(bits)//8, "big")


def channel(baps, first=0, flag=0):
    return dict(first=first, bap=baps, dithflag=flag, exp=[i%25 for i in range(len(baps))])


def mantissa_cases():
    def case(name, words, blocks, start=0, dither=()):
        args = dict(data=packed(words, start), start_bit=start, blocks=blocks, dither=dither)
        return name, "6.3", r.mantissas, args, ("reject_group",) if any(
            b in (1,2,4) and w >= t.LEVELS[b]**t.COUNT[b] for b,w in words) else ()
    for b in range(1,16):
        step = 252//t.COUNT[b]
        for first in range(0, 1 << t.BITS[b], step):
            words = [(b,v) for v in range(first,min(first+step, 1 << t.BITS[b]))]
            yield case(f"bap-{b}-{first}", words, [[channel([b]*len(words)*t.COUNT[b])]], b%8)
    for b in (1,2,4):
        for n in range(1,t.COUNT[b]):
            yield case(f"carry-{b}-{n}", [(b,7),(b,5),(b,1)],
                       [[channel([b]*n), channel([b]*(t.COUNT[b]-n+1),37)],
                        [channel([b])]], 3)
    yield case("interleaved", [(1,23),(2,79),(4,90),(3,6),(15,65535)],
               [[channel([1,2,4,0],flag=1), channel([3,2,1,15,4,0],13),
                 channel([2,1,0,0],flag=1)]], 5, [F(1,2),F(-707,1000),F(0)])
    yield case("silent", [], [[channel([0]*253)]])


def rematrix_cases():
    l = [F(i-128,256) for i in range(256)]
    rr = [F(129-i,512) for i in range(256)]
    def case(name, flags, a=252, b=252, reuse=False, **fields):
        args = dict(left=l, right=rr, last_left=a, last_right=b, rematstr=int(not reuse),
                    **fields)
        args["previous" if reuse else "rematflg"] = flags
        return name, "6.5.4, E.2.3.2", r.rematrix, args, ()
    for mask in range(16):
        flags = [mask >> i & 1 for i in range(4)]
        yield case(f"unequal-{mask}", flags, 72, 252, mask%2)
        yield case(f"full-{mask}", flags, 252, 252)
        yield case(f"cpl-{mask}", [1]*(2 if not mask else 3 if mask<3 else 4),
                   cplinu=1, cplbegf=mask)
        yield case(f"ecpl-{mask}", [1]*min(mask, 3 if mask<5 else 4),
                   cplinu=1, ecplinu=1, ecplbegf=mask, reuse=mask%2)
    for i in range(8):
        yield case(f"spx-{i}", [1]*(3 if i < 2 else 4), spxinu=1, spxbegf=i)
        yield case(f"both-{i}", [1,0], cplinu=1, cplbegf=0, spxinu=1, spxbegf=i)


def transform_cases():
    rng = random.Random(SEED+5)
    def case(name, X, short, delay=None):
        args = dict(coefficients=X, blksw=short, delay=delay)
        return name, "6.9.4."+str(short+1), r.inverse_transform, args, (
            "short_alias","literal_n","fractional_limit")
    for short in (0,1):
        for k in (0,1,126,127,128,129,254,255):
            x = [0.0]*256
            x[k] = 0.25
            yield case(f"single-{short}-{k}", x, short)
        yield case(f"clip-{short}", [0.25]*256, short, [0.75,-0.75]*128)
    for j, sequence in enumerate(((0,1,0,0), (1,1,0,1))):
        delay = None
        for i, short in enumerate(sequence):
            x = [rng.uniform(-0.01,0.01) for _ in range(256)] if i < 3 else [0.0]*256
            entry = case(f"sequence-{j}-{i}", x, short, delay)
            yield entry
            delay = r.inverse_transform(**entry[3])["delay"]


def main():
    generate("exponents", exponent_cases())
    generate("bit_allocation", allocation_cases())
    generate("mantissas", mantissa_cases())
    generate("rematrix", rematrix_cases())
    generate("inverse_transform", transform_cases())

    generate("coupling", coupling_cases())
    generate("spectral_extension", spx_cases())


def coupling_cases():
    rng = random.Random(SEED+6)
    for i in range(69):
        first = i%16
        end = [15,first-2,max(0,first-1),15][i//16%4]
        if i >= 64:
            first,end = 0,15
        if i == 68:
            first,end = 1,7
        count = end+3-first
        joins = [rng.randrange(2) for _ in range(count-1)]
        if i < 16:
            joins = [0]*(count-1)
        if i >= 48:
            joins = None
        if i == 66:
            joins = [1]*(count-1)
        n = count-sum(t.CPL_DEFAULT[1:count] if joins is None else joins)
        ch = [dict(mstrcplco=(i+j)%4, cplcoexp=[(i+k+j)%16 for k in range(n)],
                   cplcomant=[(i+j+3*k)%16 for k in range(n)])
              for j in range(2 if i%2 else 2+(i//2)%4)]
        args = dict(cplbegf=first,cplendf=end,cplbndstrc=joins,channels=ch,
                    cplmant=[F(rng.randrange(-256,256),512) for _ in range(12*count)],
                    phsflg=[k%2 for k in range(n)] if len(ch)==2 else None)
        yield f"cpl-{i}", "6.4", r.coupling, args, ("phase_per_subband","absolute_default")


def spx_cases():
    rng = random.Random(SEED+7)
    for i in range(80):
        beg = i%8
        endcode = 7 if i<32 else beg
        if i in (64,65):
            beg,endcode = 0,7
        first = r.spx_begin(beg)
        end = r.spx_end(endcode)
        copy = min((first-37)//12,(i//8)%4)
        count = (end-first)//12
        joins = [rng.randrange(2) for _ in range(count-1)]
        if i<32:
            joins = None
        if i in (64,65):
            copy = 1
            joins = [i-64]*(count-1)
        n = count-sum(t.SPX_DEFAULT[(first-25)//12+1:(end-25)//12] if joins is None else joins)
        args = dict(tc=[rng.uniform(-0.25,0.25) for _ in range(first)], spxstrtf=copy,
                    spxbegf=beg,spxendf=endcode,spxbndstrc=joins,spxblnd=i%32,
                    mstrspxco=i%4,spxcoexp=[(i+j)%16 for j in range(n)],
                    spxcomant=[(i+j)%4 for j in range(n)],
                    noise=[rng.gauss(0,1) for _ in range(end-first)],
                    spxattencod=i%32 if i<66 else None)
        yield f"spx-{i}", "E.2.6", r.spectral_extension, args, ("literal_notch","internal_notches")


if __name__ == "__main__":
    main()


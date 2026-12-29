"""Writes selection.txt, what the decoder's tests hold themselves to.

    python -I -B select_vectors.py [--check]

Every number of the file comes out of `reference.py`. The inputs are cases of
`make_vectors.py`, chosen until every value of every field, every channel range
and every address of the allocation's tables that those cases visit has been
taken, and syncframes that `frames.py` writes around random fields. `--check`
compares with the file that is there and writes nothing. The outputs of the
transform come from the cosines of the C library, whose last bit is its own:
they may differ by 4 ulp of the sum of the coefficients, or of 1 where that is
less. An ulp of the output would not do: it can be next to nothing beside what
it is a sum of.

Where the text can be read in more than one way (DOUBTS.md) the file has one
reading: the default, but for two that streams have settled. The offset of
clause 6.2.2.1 is `additive_snr`, and the default coupling band structure is
indexed by `absolute_default`.

A line is a record of words with a blank between them:

    table NAME value...
    strategy CODE digits
    alloc NAME FROM first fscod sdcycod fdcycod sgaincod dbpbcod floorcod
          csnroffst fsnroffst fgaincod cplfleak cplsleak deltoffst deltlen deltba
          exponents pointers
    transform NAME blksw coefficients output
    frame NAME size bytes
    block end-bit
    channel exponents pointers coefficients
    spx channel first sizes input noise-scale values

Exponents are the letters a to y, pointers hexadecimal digits, and pointers
are compared from bin FROM on: a coupling channel that begins at band 13 has
the low-frequency compensation in the decoder and not in the clause. WINDOW is
in units of 10^-5, as printed. `output` is step 5 of clause 6.9.4 without the
window. A real number is the bits of an f64, 16 digits, but for the
coefficients of a frame, where each is one of

    .          nought
    ?          not judged
    v          and the bits of an f32: this value
    d, c       and the bits of an f32: a factor of the next dither of the
               channel's own and of the coupled bins, the second rounded down
    r          and two f64s: the lowest and the highest it may be

The lowest and the highest are what the decoder is allowed by the precision it
documents (docs/eac3.md, "The precision of a coefficient"), see `product` and
`turned_back`. Under `spx`, `input` is the sum of what the extension is made
from, a value is that without noise, and the scale is what the noise of the
band is times.
"""
import math
import random
import struct
import sys
from fractions import Fraction as F
from pathlib import Path
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import frames
import make_vectors as mv
import reference as r
import tables as t
from verify_vectors import Addresses

LETTERS = "abcdefghijklmnopqrstuvwxy"


def f64(v):
    return struct.pack(">d", v).hex()


def f32(v):
    """The bits of an f32, and whether it has the whole of the value."""
    b = struct.pack(">f", float(v))
    return b.hex(), F(struct.unpack(">f", b)[0]) == v


def letters(exp):
    return "".join(LETTERS[e] for e in exp)


def digits(bap):
    return "".join(f"{b:x}" for b in bap)


def numbers(values):
    return ",".join(map(str, values)) or "-"


# ---- the tables and the frame strategies ----

def table_lines():
    signed = [v-65536 if v >= 32768 else v for v in t.FLOOR]
    for name, values in (
            ("LATAB", t.LATAB[:256]), ("BAPTAB", t.BAPTAB), ("BNDTAB", t.BNDTAB), ("BNDSZ", t.BNDSZ),
            ("MASKTAB", t.MASKTAB[:253]), ("HTH0", [h[0] for h in t.HTH]), ("HTH1", [h[1] for h in t.HTH]),
            ("HTH2", [h[2] for h in t.HTH]), ("SLOWDEC", t.SLOWDEC), ("FASTDEC", t.FASTDEC),
            ("SLOWGAIN", t.SLOWGAIN), ("DBPB", t.DBPB), ("FLOOR", signed), ("FASTGAIN", t.FASTGAIN),
            ("WINDOW", t.WINDOW), ("ECPL", t.ECPL), ("CPL_DEFAULT", t.CPL_DEFAULT), ("SPX_DEFAULT", t.SPX_DEFAULT)):
        yield " ".join(["table", name, *map(str, values)])
    yield " ".join(["table", "ATTEN", *(f64(float(v)) for row in t.ATTEN for v in row)])
    for code in range(32):
        yield f"strategy {code} {digits(r.frame_strategy(code))}"


# ---- the allocation ----

def allocation_lines():
    latab, baptab = t.LATAB, t.BAPTAB
    cases = []
    for name, _, _, args, _ in mv.allocation_cases():
        t.LATAB, t.BAPTAB = Addresses(latab), Addresses(baptab)
        out = r.bit_allocation(**args, additive_snr=True)
        seen = {("latab", a) for a in t.LATAB.used} | {("baptab", a) for a in t.BAPTAB.used}
        t.LATAB, t.BAPTAB = latab, baptab
        if out["psd"] is None:
            continue
        for k, v in args.items():
            if k == "first":
                seen.add((args["kind"], k, v))
            elif k in ("last", "deltbae"):
                seen.add((k, v))
            elif type(v) is int:
                seen.add((k, v))
            elif k in ("deltoffst", "deltlen", "deltba"):
                seen |= {(k, x) for x in v}
        for band, (m, raised) in enumerate(zip(out["mask"], out["excite_knee"]), out["first_band"]):
            if m > raised:
                seen.add(("hth", band, args["fscod"]))
        cases.append((name, args, out, seen))
    missing = set().union(*(c[3] for c in cases))
    chosen = []
    while missing:
        best = max(cases, key=lambda c: (len(c[3] & missing), -len(c[1]["exp"])))
        missing -= best[3]
        chosen.append(best)
        cases.remove(best)
    for name, a, out, _ in chosen:
        low = a["kind"] == "ecpl" and t.MASKTAB[a["first"]] < 22
        yield " ".join(map(str, (
            "alloc", name, t.BNDTAB[22] if low else a["first"], a["first"], a["fscod"], a["sdcycod"],
            a["fdcycod"], a["sgaincod"], a["dbpbcod"], a["floorcod"], a["csnroffst"], a["fsnroffst"],
            a["fgaincod"], a.get("cplfleak", 0), a.get("cplsleak", 0),
            *(numbers(a.get(k, ())) for k in ("deltoffst", "deltlen", "deltba")),
            letters(a["exp"]), digits(out["bap"]))))


# ---- the inverse transform ----

def transform_lines():
    window = r.WINDOW
    for name, _, _, args, _ in mv.transform_cases():
        if not (name.startswith("sequence") or name in ("single-1-0", "single-1-1")):
            continue
        r.WINDOW = (1.0,)*256
        x = r.inverse_transform(args["coefficients"], args["blksw"])["x"]
        r.WINDOW = window
        yield f"transform {name} {args['blksw']} {''.join(map(f64, args['coefficients']))} {''.join(map(f64, x))}"


# ---- the frames ----

class Words:
    """Mantissa words: every one a quantizer of up to 15 levels has, in turn."""

    def __init__(self, rng):
        self.rng = rng
        self.left = {b: [] for b in range(1, 6)}

    def take(self, b, small):
        if b > 5:
            half = 1 << t.BITS[b]-1
            v = self.rng.choice((-half, half-1, 0, *(self.rng.randrange(-half, half) for _ in range(9))))
            return (v//2 if small else v) % (2*half)
        if not self.left[b]:
            self.left[b] = list(range(t.LEVELS[b]**t.COUNT[b]))
            self.rng.shuffle(self.left[b])
        return self.left[b].pop()

    def block(self, channels, small):
        """The bits of a block whose channels have these pointers."""
        bits, held = [], {1: 0, 2: 0, 4: 0}
        for bap in channels:
            for b in bap:
                if b in held:
                    if held[b]:
                        held[b] -= 1
                        continue
                    held[b] = t.COUNT[b]-1
                if b:
                    bits.append(f"{self.take(b, small):0{t.BITS[b]}b}")
        return "".join(bits)


def grouped(rng, bins, strategy, coupled, top):
    """Random exponents up to `top` as a channel sends them."""
    size = 1 << strategy-1
    n = (bins-(not coupled)+3*(size-1))//(3*size)
    absexp = rng.randrange(top//2+1 if coupled else min(top, 15)+1)
    at, words = absexp << coupled, []
    for _ in range(n):
        w = 0
        for _ in range(3):
            d = rng.randint(max(-2, -at), min(2, top-at))
            at += d
            w = 5*w+d+2
        words.append(w)
    return dict(strategy=strategy, absexp=absexp, gexp=words)


class Span:
    """What the decoder may hold: from `lo` to `hi`, an open end left out."""

    def __init__(self, lo, hi=None, lo_open=False, hi_open=False):
        self.lo, self.hi = lo, lo if hi is None else hi
        self.lo_open, self.hi_open = lo_open, hi_open

    def exact(self):
        return self.lo == self.hi

    def turned(self):
        return Span(-self.hi, -self.lo, self.hi_open, self.lo_open)

    def ends(self):
        """The first and the last f64 inside."""
        a, b = float(self.lo), float(self.hi)
        if F(a) < self.lo or self.lo_open and F(a) == self.lo:
            a = math.nextafter(a, math.inf)
        if F(b) > self.hi or self.hi_open and F(b) == self.hi:
            b = math.nextafter(b, -math.inf)
        return a, b


def around(spans):
    """The least span that has all of these in it."""
    lo, lo_open = min((s.lo, s.lo_open) for s in spans)
    hi, closed = max((s.hi, not s.hi_open) for s in spans)
    return Span(lo, hi, lo_open, not closed)


def pieces(span, marks):
    """The span cut at the marks inside it."""
    at = [span.lo, *sorted(m for m in marks if span.lo < m < span.hi), span.hi]
    return [Span(span.lo)] if span.exact() else [Span(a, b) for a, b in zip(at, at[1:])]


def last_bit(p):
    """The last of the first 15 bits of p."""
    p = abs(p)
    k = p.numerator.bit_length()-p.denominator.bit_length()
    return F(2)**(k-(p < F(2)**k)-14)


def mantissa(value, bap, exp):
    """A level of a symmetric quantizer is held to 15 bits, and nought is nought."""
    half = F(1, 1 << 16+exp) if 1 <= bap <= 5 and value else 0
    return Span(value-half, value+half)


def product(coefficient, scale):
    """A coupled coefficient: the product rounded down to 15 bits, and turned
    after that where a phase flag says so."""
    lo, hi = coefficient.lo*abs(scale), coefficient.hi*abs(scale)
    if lo == hi and (lo == 0 or (lo/last_bit(lo)).denominator == 1):
        span = Span(lo)
    else:
        ends = [lo, hi]
        if last_bit(lo) != last_bit(hi):
            ends.append(max(last_bit(lo), last_bit(hi))*(1 << 14)*(1 if lo > 0 else -1))
        span = Span(min(p-last_bit(p) for p in ends), hi, True)
    return span.turned() if scale < 0 else span


def turned_back(total, right, a, b):
    """Left, or right, from a sum, or a difference, of coefficients with the
    exponents a and b. Both are taken down to the smaller exponent, where q is
    the last bit. One 16 bits or more under the other is nought there (D2): it
    is less than q/2, or -q/2, and the other, a mantissa of 15 bits, is the
    result as it is. Else a result of 2^15 q and more has a bit too many, and
    loses it (D1)."""
    q = F(2)**(-15-min(a, b))
    full = q*(1 << 15)
    out = []
    for p in pieces(total, (-full, full)):
        lost = q if p.lo >= full or p.hi <= -full else 0
        if a == b:
            out.append(Span(p.lo-lost, p.hi))
        elif abs(a-b) >= 16:
            small_right = right and b > a       # it was taken away, not added
            out.append(Span(p.lo-q/2, p.hi+q/2, not small_right, small_right))
        else:
            out.append(Span(p.lo-q-lost, p.hi+(q if right else 0), True, right))
    return around(out)


def token(kind, value, span):
    if kind == "?" or kind == "v" and span.exact() and not value:
        return "?" if kind == "?" else "."
    if kind == "v" and not span.exact():
        assert span.lo <= value <= span.hi
        return "r"+"".join(map(f64, span.ends()))
    text, whole = f32(value)
    assert whole
    return kind+text


def frame_lines(name, rng, words, acmod, ends, lfe=None, joint=None, spx=None, remat=(), csnr=30, top=24,
                blocks=1, small=False, dba=False, alike=False):
    """One frame and what the reference makes of it. `ends` has the last bin and
    one of each full bandwidth channel, `joint` the fields of a coupling
    channel with its kind and range, `spx` those of the extension."""
    ba = [rng.randrange(n) for n in (4, 4, 4, 4, 8)]
    channels = []
    for ch, end in enumerate(ends):
        c = dict(channels[0]) if ch and alike else grouped(rng, end, 1+rng.randrange(3), False, top)
        c.update(fsnr=rng.randrange(16), fgain=rng.randrange(8), dithflag=int(not (any(remat) or spx) and rng.random() < 0.7))
        if end >= 73:
            c["chbwcod"] = (end-73)//3
        if dba and ch % 2 == 0:
            n = rng.randrange(1, 9)
            c["dba"] = ([rng.randrange(6) for _ in range(n)], [rng.randrange(1, 5) for _ in range(n)], [rng.randrange(8) for _ in range(n)])
        channels.append(c)
    if lfe:
        lfe = dict(grouped(rng, 7, 1, False, top), fsnr=rng.randrange(16), fgain=rng.randrange(8))
    kw = {}
    if joint:
        first, end = joint["first"], joint["end"]
        j = dict(grouped(rng, end-first, 1+rng.randrange(3), True, top), fsnr=rng.randrange(16), fgain=rng.randrange(8),
                 cplfleak=rng.randrange(8), cplsleak=rng.randrange(8), **joint["fields"])
        kw[joint["kind"]] = j
        for ch in joint["channels"]:
            channels[ch].update(joint["of"][ch])
    if spx:
        kw["spx"] = spx["fields"]
        for ch, fields in spx["of"].items():
            channels[ch].update(fields)
    # exponents and allocation, in the order the mantissas are coded in
    order = []
    for ch, c in enumerate(channels):
        order.append((ch, "fbw", 0, ends[ch], c))
        if joint and ch == joint["channels"][0]:
            order.append(("cpl", joint["kind"], first, end, j))
    if lfe:
        order.append(("lfe", "lfe", 0, 7, lfe))
    exps, baps = {}, {}
    for key, kind, lo, hi, c in order:
        exps[key] = r.exponents(kind, lo, hi-1, c["strategy"], c["absexp"], c["gexp"])["exp"]
        delta = dict(deltbae=1, deltnseg=len(c["dba"][0])-1, deltoffst=c["dba"][0], deltlen=c["dba"][1], deltba=c["dba"][2]) if "dba" in c else {}
        leaks = dict(cplfleak=c["cplfleak"], cplsleak=c["cplsleak"]) if lo else {}
        baps[key] = r.bit_allocation(kind, lo, hi-1, exps[key], 0, *ba, csnr, c["fsnr"], c["fgain"], **leaks, **delta,
                                     block_fine=[x[4]["fsnr"] for x in order], additive_snr=True)["bap"]
    text = [words.block([baps[o[0]] for o in order], small) for _ in range(blocks)]
    data, starts = frames.write(acmod, channels, lfe=lfe, remat=remat, ba=ba, csnr=csnr, mantissas=text, **kw)
    size = min(4096, (starts[-1]+len(text[-1])+7)//8//2*2+24)
    data, starts = frames.write(acmod, channels, lfe=lfe, remat=remat, ba=ba, csnr=csnr, mantissas=text, size=size, **kw)
    yield f"frame {name} {size} {data.hex().rstrip('0')}"
    for start in starts:
        coded = [dict(first=lo, exp=exps[key], bap=baps[key], dithflag=0) for key, _, lo, _, _ in order]
        got = r.mantissas(data, start, [coded])["blocks"][0]
        yield f"block {got['end_bit']}"
        value = {k[0]: [b["coefficient"] for b in c["bins"]] for k, c in zip(order, got["channels"])}
        held = {key: [mantissa(v, b, e) for v, b, e in zip(value[key], baps[key], exps[key])] for key, *_ in order}
        dith = {ch: c["dithflag"] for ch, c in enumerate(channels)}
        full, span, mark = {}, {}, {}
        for key, _, lo, hi, _ in order:
            if key == "cpl":
                continue
            full[key] = value[key]+[F(0)]*(256-hi)
            span[key] = held[key]+[Span(F(0))]*(256-hi)
            mark[key] = ["v"]*256
            if dith.get(key):
                for k, b in enumerate(baps[key]):
                    if b == 0:
                        full[key][k], mark[key][k] = F(1, 1 << exps[key][k]), "d"
        if joint and joint["kind"] == "ecpl":       # not in the reference
            for ch in joint["channels"]:
                mark[ch][first:end] = "?"*(end-first)
        elif joint:
            j = joint["fields"]
            two = [dict(zip(("mstrcplco", "cplcoexp", "cplcomant"), joint["of"][ch]["cplco"])) for ch in joint["channels"]]
            ask = lambda common: r.coupling(j["cplbegf"], joint["cplendf"], common, two, j["cplbndstrc"], j.get("phsflg"), absolute_default=True)
            y, unit = ask(value["cpl"]), ask([F(1)]*(end-first))
            for n, ch in enumerate(joint["channels"]):
                for k in range(end-first):
                    scale, at = unit["channels"][n]["chmant"][k], first+k
                    if baps["cpl"][k] == 0 and dith[ch]:
                        full[ch][at], mark[ch][at] = scale/(1 << exps["cpl"][k]), "c"
                    else:
                        full[ch][at], span[ch][at] = y["channels"][n]["chmant"][k], product(held["cpl"][k], scale)
        if acmod == 2:
            where = {}
            if joint:
                where = dict(cplinu=1, **({"cplbegf": joint["fields"]["cplbegf"]} if joint["kind"] == "cpl" else dict(ecplinu=1, ecplbegf=joint["fields"]["ecplbegf"])))
            if spx:
                where.update(spxinu=1, spxbegf=spx["fields"]["spxbegf"])
            z = r.rematrix(full[0], full[1], ends[0]-1, ends[1]-1, 1, remat, **where)
            for f, band in zip(z["rematflg"], z["bands"]):
                for k in range(band[0], band[1]+1) if f and band else ():
                    a, b, l, m = exps[0][k], exps[1][k], span[0][k], span[1][k]
                    span[0][k] = turned_back(Span(l.lo+m.lo, l.hi+m.hi), False, a, b)
                    span[1][k] = turned_back(Span(l.lo-m.hi, l.hi-m.lo), True, a, b)
            full[0], full[1] = z["left"], z["right"]
        extended = []
        if spx:
            f = spx["fields"]
            lo = r.spx_begin(f["spxbegf"])
            for ch, c in spx["of"].items():
                blend, master, ex, ma = c["spxco"]
                assert all(x.exact() for x in span[ch][:lo]), name
                hi = r.spx_end(f["spxendf"])
                y = r.spectral_extension(list(map(float, full[ch][:lo])), f["spxstrtf"], f["spxbegf"], f["spxendf"], blend, master,
                                         ex, ma, [0.0]*(hi-lo), f["spxbndstrc"], c.get("spxattencod"))
                scale = [32*float(co)*e*nb for co, e, nb in zip(y["spxco"], y["rmsenergy"], y["nblendfact"])]
                mark[ch][lo-2:hi] = "?"*(hi-lo+2)
                extended.append(f"spx {ch} {lo-2} {numbers(y['sizes'])} {f64(math.fsum(abs(float(v)) for v in full[ch][:lo]))} {''.join(map(f64, scale))} {''.join(map(f64, y['tc'][lo-2:hi]))}")
        for key, _, _, hi, _ in order:
            if key != "cpl":
                cells = map(token, mark[key], full[key], span[key])
                yield f"channel {letters(exps[key])} {digits(baps[key])} {''.join(cells).rstrip('.')}"
        yield from extended


def coupled(rng, begin, end_code, channels, joins=(), phase=False):
    """Standard coupling with random coordinates; no `joins` is the default."""
    count = end_code+3-begin
    shape = [int(rng.random() < 0.4) for _ in range(count-1)] if joins == "random" else None
    n = count-sum(shape if shape is not None else t.CPL_DEFAULT[begin+1:begin+count])
    f = dict(cplbegf=begin, cplendf=max(end_code, 0), cplbndstrc=shape)
    if phase:
        f["phsflg"] = [k % 2 for k in range(1, n+1)]
    of = {ch: dict(cplco=(rng.randrange(4), [rng.choice((0, 1, 2, 3, 5, 15)) for _ in range(n)], [rng.randrange(16) for _ in range(n)])) for ch in channels}
    return dict(kind="cpl", first=37+12*begin, end=37+12*(end_code+3), cplendf=end_code, channels=channels, fields=f, of=of)


def enhanced(code, end):
    """Enhanced coupling in one band as far as the syntax lets it."""
    lo, hi = t.ECPL.index(r.ecpl_start(code)), t.ECPL.index(end)
    n = 1+sum(s <= max(lo, 8) for s in range(lo+1, hi))
    return dict(kind="ecpl", first=t.ECPL[lo], end=end, channels=[0, 1], of={ch: dict(ecplamp=[0]*n) for ch in (0, 1)},
                fields=dict(ecplbegf=code, ecplendf=hi-7, ecplbndstrc=[1]*max(0, hi-max(lo, 8)-1)))


def extension(rng, start, begin, end, channels, master, joins=None, atten=None):
    count = (r.spx_end(end)-r.spx_begin(begin))//12
    lo = (r.spx_begin(begin)-25)//12
    n = count-sum(t.SPX_DEFAULT[lo+1:lo+count] if joins is None else joins)
    of = {ch: dict(spxco=(rng.randrange(32), master, [rng.choice((0, 1, 2, 4, 7, 15)) for _ in range(n)], [rng.randrange(4) for _ in range(n)]),
                   spxattencod=atten) for ch in channels}
    return dict(fields=dict(spxstrtf=start, spxbegf=begin, spxendf=end, spxbndstrc=joins), of=of)


def all_frames():
    rng = random.Random(102366)
    words = Words(rng)
    make = lambda name, *a, **k: frame_lines(name, rng, words, *a, **k)
    yield from make("two-blocks", 7, [253, 73, 133, 97, 76], lfe=True, csnr=22, blocks=2)
    yield from make("delta", 6, [223, 118, 85, 100], csnr=24, dba=True)
    yield from make("narrow", 3, [79, 82, 88], lfe=True, csnr=29, top=12)
    for i, (a, b) in enumerate(((253, 253), (73, 160), (91, 76))):
        yield from make(f"rematrix-{i}", 2, [a, b], remat=[[1, 1, 1, 1], [1, 0, 0, 1], [0, 1, 1, 1]][i], csnr=[20, 27, 33][i])
    for begin, flags in ((0, [1, 1]), (1, [1, 0, 1]), (2, [0, 1, 1]), (4, [1, 1, 1, 1])):
        j = coupled(rng, begin, begin+3, [0, 1], joins="random", phase=begin != 1)
        yield from make(f"coupled-rematrix-{begin}", 2, [j["first"]]*2, joint=j, remat=flags, csnr=30, blocks=1+(begin == 4))
    for code, flags in ((1, [1]), (2, [1, 1]), (4, [1, 1, 1]), (5, [1, 1, 1, 1])):
        j = enhanced(code, 97)
        yield from make(f"enhanced-rematrix-{code}", 2, [j["first"]]*2, joint=j, remat=flags, csnr=28)
    j = coupled(rng, 6, 13, [0, 2, 4])
    yield from make("coupled-default", 7, [109, 73, 109, 73, 109], lfe=True, joint=j, csnr=25)
    j = coupled(rng, 10, 15, [1, 2], joins="random")
    yield from make("coupled-high", 3, [73, 157, 157], joint=j, csnr=27)
    yield from make("extended-default", 1, [85], spx=extension(rng, 0, 3, 7, [0], 0, atten=9), csnr=52, top=5)
    yield from make("extended-wrap", 1, [49], spx=extension(rng, 1, 0, 3, [0], 1, joins=[0, 1, 0, 0, 1, 0], atten=30), csnr=52, top=5)
    yield from make("extended-high", 1, [133], spx=extension(rng, 3, 6, 5, [0], 3, joins=[1, 0, 1]), csnr=52, top=5)
    # the sum and the difference go back to left and right before they are extended
    s = extension(rng, 0, 1, 1, [0, 1], 2, joins=[1, 0])
    yield from make("extended-rematrix", 2, [61, 61], spx=s, remat=[0, 1, 1], csnr=60, top=3, small=True, alike=True)
    j = coupled(rng, 0, 0, [0, 1])
    s = extension(rng, 0, 2, 2, [], 0, joins=[0, 1])
    yield from make("coupled-below-extension", 2, [37, 37], joint=j, spx=s, remat=[1, 1], csnr=40, top=8)
    # a flag turns a product after it is rounded: long mantissas, then dither
    for name, csnr in (("turned", 48), ("turned-dither", 21)):
        j = coupled(rng, 3, 6, [0, 1], joins=(), phase=True)
        yield from make(name, 2, [j["first"]]*2, joint=j, remat=[0]*4, csnr=csnr, top=10 if csnr > 40 else 24)


def reals(text):
    return struct.unpack(f">{len(text)//16}d", bytes.fromhex(text))


def same(old, new):
    """Whether two lines say the same, but for the C library's last bits."""
    a, b = old.split(" "), new.split(" ")
    if a[0] != "transform" or a[:-1] != b[:-1] or len(a[-1]) != len(b[-1]):
        return old == new
    near = 4*math.ulp(max(1.0, math.fsum(map(abs, reals(a[3])))))
    return all(abs(x-y) <= near for x, y in zip(reals(a[-1]), reals(b[-1])))


def main():
    lines = [*table_lines(), *allocation_lines(), *transform_lines(), *all_frames()]
    text = "\n".join(lines)+"\n"
    out = HERE/"selection.txt"
    if "--check" in sys.argv[1:]:
        there = out.read_text(encoding="ascii").splitlines()
        other = [new for old, new in zip(there, lines) if not same(old, new)]
        for line in other[:5]:
            print("differs:", line[:60])
        good = not other and len(there) == len(lines)
        print("selection.txt is what the reference gives" if good else "selection.txt differs")
        return int(not good)
    out.write_text(text, encoding="ascii", newline="\n")
    size = {}
    for line in lines:
        k = line.split(" ", 1)[0]
        size[k] = [size.get(k, [0, 0])[0]+1, size.get(k, [0, 0])[1]+len(line)+1]
    print(len(text), size)
    return 0


if __name__ == "__main__":
    sys.exit(main())

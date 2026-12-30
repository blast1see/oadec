"""Writes selection.txt, what the decoder's tests hold themselves to.

    python -I -B select_vectors.py [--check]

Every number of the file comes out of `reference.py`, and for the adaptive
hybrid transform out of `hybrid/aht.py`. The inputs are cases of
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
    halloc             as alloc, with the pointers of the hybrid transform
    hybrid NAME exponent mantissas coefficients

Exponents are the letters a to y, pointers the digits 0 to 9 and then a to j,
and either is `=` where it is what the block before had. Pointers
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
    h, k       the same, where the channel, or the coupling channel, has the
               hybrid transform
    r          and two f64s: the lowest and the highest it may be

The lowest and the highest are what the decoder is allowed by the precision it
documents (docs/eac3.md, "The precision of a coefficient"), see `product` and
`turned_back`. Under `spx`, `input` is the sum of what the extension is made
from, a value is that without noise, and the scale is what the noise of the
band is times.

A coefficient of the hybrid transform is written as the decoder holds it: the
six mantissas cut to 2^-15 and the sum of the transform to 15 bits (`Payload`).
What the reference makes of the same bits is no further from it than those two
cuts allow, or the file is not written (`across`). The mantissas of `hybrid`
are in units of 2^-15, its coefficients the reference's own.
"""
import math
import random
import struct
import sys
from fractions import Fraction as F
from pathlib import Path
HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE/"hybrid")]
import aht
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
    return "".join("0123456789abcdefghij"[b] for b in bap)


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
        held = {1: 0, 2: 0, 4: 0}
        return "".join(self.channel(bap, held, small) for bap in channels)

    def channel(self, bap, held, small):
        """Those of one channel; `held` has what is left of the groups."""
        bits = []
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


def own_exponent(v):
    """The exponent of a coefficient that came out of the transform across the
    blocks: its mantissa uses all of the 15 bits. None for nought."""
    if not v:
        return None
    m, e = math.frexp(v)
    return 1-e if m == -0.5 else -e


def turned_back(total, right, a, b):
    """Left, or right, from a sum, or a difference, of coefficients with the
    exponents a and b. Both are taken down to the smaller exponent, where q is
    the last bit. One 16 bits or more under the other is nought there (D2): it
    is less than q/2, or -q/2, and the other, a mantissa of 15 bits, is the
    result as it is. Else a result of 2^15 q and more has a bit too many, and
    loses it (D1). A coefficient of nought that came out of the transform across
    the blocks has no exponent, and leaves the other as it is."""
    if a is None or b is None:
        return total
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
        yield from after(name, acmod, ends, order, exps, baps, value, held, dith, joint, spx, remat)


def after(name, acmod, ends, order, exps, baps, value, held, dith, joint, spx, remat, hybrid=(), written=None):
    """The records of the channels of a block, from the values of its mantissas.
    `hybrid` are the channels with the hybrid transform, and `written` what the
    block before said of the exponents and pointers, which is not said again."""
    full, span, mark = {}, {}, {}
    if joint:
        first, end = joint["first"], joint["end"]
    for key, _, lo, hi, _ in order:
        if key == "cpl":
            continue
        full[key] = value[key]+[F(0)]*(256-hi)
        span[key] = held[key]+[Span(F(0))]*(256-hi)
        mark[key] = ["v"]*256
        if dith.get(key):
            for k, b in enumerate(baps[key]):
                if b == 0:
                    full[key][k], mark[key][k] = F(1, 1 << exps[key][k]), "h" if key in hybrid else "d"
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
                    full[ch][at], mark[ch][at] = scale/(1 << exps["cpl"][k]), "k" if "cpl" in hybrid else "c"
                else:
                    full[ch][at], span[ch][at] = y["channels"][n]["chmant"][k], product(held["cpl"][k], scale)
    if acmod == 2:
        where = {}
        if joint:
            where = dict(cplinu=1, **({"cplbegf": joint["fields"]["cplbegf"]} if joint["kind"] == "cpl" else dict(ecplinu=1, ecplbegf=joint["fields"]["ecplbegf"])))
        if spx:
            where.update(spxinu=1, spxbegf=spx["fields"]["spxbegf"])
        z = r.rematrix(full[0], full[1], ends[0]-1, ends[1]-1, 1, remat, **where)
        kept = [[own_exponent(v) for v in full[ch]] if ch in hybrid else exps[ch] for ch in (0, 1)]
        for f, band in zip(z["rematflg"], z["bands"]):
            for k in range(band[0], band[1]+1) if f and band else ():
                a, b, l, m = kept[0][k], kept[1][k], span[0][k], span[1][k]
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
            said = [letters(exps[key]), digits(baps[key])]
            if written is not None:
                said, written[key] = ["=" if w == b else w for w, b in zip(said, written.get(key, ("", "")))], said
            yield f"channel {' '.join(said)} {''.join(cells).rstrip('.')}"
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


# ---- the adaptive hybrid transform ----

UNIT = 32768
# the transform across the blocks, [mantissa][block]: the reference's, and to 13 bits
ACROSS = [aht.transform([int(i == j) for i in range(6)], 0)["C"] for j in range(6)]
ACROSS13 = [[round(8192*x) for x in row] for row in ACROSS]


def hybrid_table_lines():
    yield " ".join(["table", "HEBAPTAB", *map(str, aht.HEBAPTAB)])
    yield " ".join(["table", "HEBAP_BITS", *map(str, aht.WIDTH)])
    signed = lambda v: v-65536 if v is not None and v >= 32768 else v
    for name, col in (("REMAP1", 0), ("REMAP2", 2), ("REMAP4", 4)):
        # a, b, and b of the codes below nought, whose a is the same
        rows = [(*map(signed, up[col:col+2]), signed(down[col+1])) for up, down in zip(aht.REMAP[::2], aht.REMAP[1::2])]
        assert [up[col] for up in aht.REMAP[::2]] == [down[col] for down in aht.REMAP[1::2]]
        yield " ".join(["table", name, *(str(v) for row in rows if None not in row for v in row)])


def hybrid_allocation_lines():
    left = []
    for name, a in hybrid_module("make_vectors").allocations():
        out = aht.bit_allocation(**a, additive_snr=True)
        if out["psd"] is None:
            continue
        low = a["kind"] == "ecpl" and t.MASKTAB[a["first"]] < 22
        skip = t.BNDTAB[22]-a["first"] if low else 0
        seen = {("address", x) for x in out["address"][skip:]} | {(a["kind"], h) for h in out["hebap"][skip:]}
        left.append((name, a, out, seen, a["first"]+skip))
    missing = set().union(*(c[3] for c in left))
    assert {("address", x) for x in range(64)} <= missing
    while missing:
        best = max(left, key=lambda c: (len(c[3] & missing), -len(c[1]["exp"])))
        missing -= best[3]
        left.remove(best)
        name, a, out, _, begin = best
        yield " ".join(map(str, (
            "halloc", name, begin, *(a[k] for k in ("first", "fscod", "sdcycod", "fdcycod", "sgaincod", "dbpbcod",
                                                  "floorcod", "csnroffst", "fsnroffst", "fgaincod")),
            a.get("cplfleak", 0), a.get("cplsleak", 0), *(numbers(a.get(k, ())) for k in ("deltoffst", "deltlen", "deltba")),
            letters(a["exp"]), digits(out["hebap"]))))


def hybrid_module(name):
    """A file of `hybrid/` that has the name of one here."""
    import importlib.util
    spec = importlib.util.spec_from_file_location("hybrid_"+name, HERE/"hybrid"/(name+".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def hybrid_transform_lines():
    for name, a in hybrid_module("make_vectors").transforms():
        if name.startswith("basis") or name.startswith("random") and int(name[7:]) < 12:
            pre = [F(v)*UNIT for v in a["pre"]]
            assert all(v.denominator == 1 for v in pre)
            yield f"hybrid {name} {a['exp']} {numbers(pre)} {''.join(map(f64, aht.transform(a['pre'], a['exp'])['coefficients']))}"


class Payload:
    """Payloads of the hybrid transform that among them have every pointer,
    gain and kind of code: `missing` is what none has had so far."""

    def __init__(self, rng):
        self.rng = rng
        self.missing = {("pointer", h) for h in range(20)} | {("mode", m) for m in range(4)}
        for mode in range(4):
            for h in range(8, 20):
                self.missing |= {("gain", mode, h, g) for g in self.gains(mode, h)}
        for h in range(8, 20):
            self.missing |= {("scalar", h, 1), ("scalar", h, -1)}
        for h in range(8, 17):
            self.missing |= {(g, h, kind) for g in (2, 4) for kind in ("small", "large", "large below nought")}
        self.missing |= {("last section", n) for n in (1, 2, 3)}

    @staticmethod
    def gains(mode, h):
        return aht.GAINS[mode] if mode and h < aht.LIMIT[mode] else (1,)

    def code(self, h, gain):
        """The bits of one mantissa."""
        rng, m = self.rng, aht.WIDTH[h]
        if gain == 1:
            top = (1 << m-1)-1
            for sign in (1, -1):
                if ("scalar", h, sign) in self.missing:
                    self.missing.discard(("scalar", h, sign))
                    return f"{sign*top % (1 << m):0{m}b}"
            return f"{rng.randint(-top, top) % (1 << m):0{m}b}"
        n, long = m-gain//2, m-(gain == 2)
        kinds = [k for k in ("small", "large", "large below nought") if (gain, h, k) in self.missing] or ["small", "small", "large", "large below nought"]
        kind = rng.choice(kinds)
        self.missing.discard((gain, h, kind))
        half = 1 << long-1
        if kind == "small":
            top = (1 << n-1)-1
            return f"{rng.randint(-top, top) % (1 << n):0{n}b}"
        v = rng.randrange(half) if kind == "large" else rng.randrange(half, 2*half)
        return f"{1 << n-1:0{n}b}{v:0{long}b}"

    def take(self, hebap, mode):
        """The payload of a channel with these pointers."""
        rng = self.rng
        self.missing -= {("pointer", h) for h in hebap} | {("mode", mode)}
        gains = []
        for h in hebap:
            choice = self.gains(mode, h)
            if h >= 8:
                wanted = [g for g in choice if ("gain", mode, h, g) in self.missing]
                gains.append(rng.choice(wanted or choice))
                self.missing.discard(("gain", mode, h, gains[-1]))
            else:
                gains.append(None)
        coded = [aht.GAINS[mode].index(g) for h, g in zip(hebap, gains) if mode and 8 <= h < aht.LIMIT[mode]]
        bits = [f"{mode:02b}"]
        if mode == 3:
            if coded:
                self.missing.discard(("last section", (len(coded)-1) % 3+1))
            coded += [rng.randrange(3) for _ in range(-len(coded) % 3)]
            bits += [f"{9*a+3*b+c:05b}" for a, b, c in zip(*[iter(coded)]*3)]
        else:
            bits += map(str, coded)
        for h, g in zip(hebap, gains):
            if h >= 8:
                bits += [self.code(h, g) for _ in range(6)]
            elif h:
                bits.append(f"{rng.randrange(1 << aht.WIDTH[h]):0{aht.WIDTH[h]}b}")
        return "".join(bits)


def cut(item, h, gain):
    """A mantissa as the decoder holds it, in units of 2^-15, and what may lie
    between the reference's value and that: the value is cut towards nought,
    and a large code below nought is the turned value of its mirror, where the
    table has a rounded constant for each side."""
    v = item["value"]*UNIT
    n = item["width"]
    if item["kind"] == "large" and item["code"] >> n-1:
        mirror = item["code"] ^ (1 << n)-1
        tag = aht.WIDTH[h]-gain//2
        data = int(f"{1 << tag-1:0{tag}b}{mirror:0{n}b}".ljust(40, "0"), 2).to_bytes(5, "big")
        whole = -math.trunc(aht._scalar(aht._Bits(data, 0), h, gain, False, False)["value"]*UNIT)
        up, down = aht.REMAP[2*(h-8)], aht.REMAP[2*(h-8)+1]
        q = lambda u: F(u-65536 if u >= 32768 else u)
        a, b, below = q(up[gain]), q(up[gain+1]), q(down[gain+1])
        apart = below+b-(UNIT+a)/(1 << n-1)
        assert apart-1 <= v-whole <= apart, (h, gain, item)
        return whole, (apart-1, apart)
    whole = math.trunc(v)
    return whole, (0, 0) if whole == v else (0, 1) if v > 0 else (-1, 0)


def across(row, h, gain, exp):
    """The six coefficients of a bin as the decoder holds them."""
    if h < 8:
        whole = [int(p["value"]*UNIT) for p in row["pre"]]
        assert whole == [p["value"]*UNIT for p in row["pre"]]
        apart = [(0, 0)]*6
    else:
        whole, apart = zip(*(cut(p, h, gain) for p in row["pre"]))
    said = aht.transform([p["value"] for p in row["pre"]], 0)["C"]
    out = []
    near = sum(abs(v)+1.25 for v in whole)*2.0**-14+1e-9     # a cosine to 13 bits
    for m in range(6):
        total = sum(v*c[m] for v, c in zip(whole, ACROSS13))
        s = max(abs(total).bit_length()-15, 0)
        ours = F(total >> s << s, 8192)
        ends = [sorted((float(a)*c[m], float(b)*c[m])) for (a, b), c in zip(apart, ACROSS)]
        last = float(last_bit(ours)) if ours else 0
        assert sum(e[0] for e in ends)-near <= said[m]*UNIT-ours <= sum(e[1] for e in ends)+near+last, (h, gain, m)
        out.append(ours/UNIT/(1 << exp))
    return out


def walked(rng, bins, strategy, coupled, top, active):
    """Random exponents over the first `active` bins, and from there up to 24."""
    size = 1 << strategy-1
    n = (bins-(not coupled)+3*(size-1))//(3*size)
    absexp = rng.randrange(1, top//2+1 if coupled else min(top, 15)+1)
    at, words, bin_ = absexp << coupled, [], int(not coupled)
    for _ in range(n):
        w = 0
        for _ in range(3):
            d = min(2, 24-at) if bin_ >= active else rng.randint(max(-2, -at), min(2, top-at))
            at, w, bin_ = at+d, 5*w+d+2, bin_+size
        words.append(w)
    return dict(strategy=strategy, absexp=absexp, gexp=words)


def hybrid_lines(name, rng, words, payload, seen, acmod, ends, modes, active, csnr, lfe=None, joint=None, spx=None, remat=(),
                 dither=(), regions=(), codes=None, top=20, small=False, alike=False):
    """A frame of six blocks. `modes` has the gain mode of each channel with the
    hybrid transform, by its number, "cpl" or "lfe", and `regions` the blocks
    from which a channel without it sends new exponents, or a coupling channel
    its strategy. `codes` are the frame strategies, if the frame has them."""
    ba = [rng.randrange(n) for n in (4, 4, 4, 4)]+[0]
    keys = list(range(len(ends)))+(["cpl"] if joint else [])+(["lfe"] if lfe else [])
    regions = dict(regions)
    fields = {}
    for key in keys:
        coupled_ = key == "cpl"
        bins = joint["end"]-joint["first"] if coupled_ else 7 if key == "lfe" else ends[key]
        strategies = [0]*6
        if codes and key != "lfe":
            strategies = list(r.frame_strategy(codes[key]))
        else:
            for b in (0, *(regions.get(key, ()) if not coupled_ else ())):
                strategies[b] = 1 if key == "lfe" else rng.choice((1, 1, 2))
        sent = {b: walked(rng, bins, x, coupled_, top, active.get(key, 8)) for b, x in enumerate(strategies) if x}
        c = dict(sent.pop(0), later=sent, fsnr=rng.randrange(16), fgain=rng.randrange(8), aht=int(key in modes))
        if codes and key != "lfe":
            c["code"] = codes[key]
        if key not in ("cpl", "lfe"):
            if key and alike:
                c = dict(fields[0], aht=int(key in modes))
            c["dithflag"] = int(key in dither)
            if bins >= 73:
                c["chbwcod"] = (bins-73)//3
        fields[key] = c
    channels = [fields[ch] for ch in range(len(ends))]
    kw = {}
    if joint:
        fields["cpl"].update(cplfleak=rng.randrange(8), cplsleak=rng.randrange(8), **joint["fields"], restated=regions.get("cpl", ()))
        kw[joint["kind"]] = fields["cpl"]
        for ch in joint["channels"]:
            channels[ch].update(joint["of"][ch])
    if spx:
        kw["spx"] = spx["fields"]
        for ch, f in spx["of"].items():
            channels[ch].update(f)
    order = []
    for ch in range(len(ends)):
        order.append((ch, "fbw", 0, ends[ch], fields[ch]))
        if joint and ch == joint["channels"][0]:
            order.append(("cpl", joint["kind"], joint["first"], joint["end"], fields["cpl"]))
    if lfe:
        order.append(("lfe", "lfe", 0, 7, fields["lfe"]))
    # exponents and pointers of every block
    exps, baps = [], []
    for b in range(6):
        exps.append(dict(exps[-1]) if b else {})
        baps.append(dict(baps[-1]) if b else {})
        for key, kind, lo, hi, c in order:
            new = c["later"].get(b) if b else c
            if new:
                e = exps[b][key] = r.exponents(kind, lo, hi-1, new["strategy"], new["absexp"], new["gexp"])["exp"]
                leaks = dict(cplfleak=c["cplfleak"], cplsleak=c["cplsleak"]) if lo else {}
                out = aht.bit_allocation(kind=kind, first=lo, last=hi-1, exp=e, fscod=0, **dict(zip(("sdcycod", "fdcycod", "sgaincod", "dbpbcod", "floorcod"), ba)),
                                         csnroffst=csnr, fsnroffst=c["fsnr"], fgaincod=c["fgain"], **leaks,
                                         block_fine=[x[4]["fsnr"] for x in order], additive_snr=True)
                baps[b][key] = out["hebap" if key in modes else "bap"]
                # where a band below 20 lies 256 above the one before, the decoder's
                # low-frequency compensation sets the two apart (docs/eac3.md)
                power = out["bndpsd"][:max(0, 21-out["first_band"])]
                if kind == "ecpl" and any(x+256 == y for x, y in zip(power, power[1:])):
                    return
    # which channels a bit is sent for: the reference's word, and that of the frame
    six = lambda key: [fields[key]["strategy"], *(fields[key]["later"].get(b, {"strategy": 0})["strategy"] for b in range(1, 6))]
    more = {}
    if joint:
        more = dict(cplinu=[1]*6, cplstre=[int(b == 0 or b in regions.get("cpl", ())) for b in range(6)])
    how = dict(chexpstr=[list(x) for x in zip(*map(six, range(len(ends))))], **({"cplexpstr": six("cpl")} if joint else {}))
    if codes:
        how = dict(frmchexpstr=[codes[ch] for ch in range(len(ends))], **({"frmcplexpstr": codes["cpl"]} if joint else {}))
    sent = aht.eligibility(1, lfeexpstr=six("lfe") if lfe else None, **how, **more)["fields"]
    label = {"cpl": "cplahtinu", "lfe": "lfeahtinu"}
    sent = [key for key in ["cpl", *range(len(ends)), "lfe"] if label.get(key, f"chahtinu[{key}]") in sent]
    assert sent == [key for key in ["cpl", *range(len(ends)), "lfe"] if key in fields and frames.once(fields[key], 6)] and set(modes) <= set(sent)
    seen |= {("no bit", key if key in label else "channel") for key in keys if key not in sent}
    seen.add(("frame strategies", bool(codes)))
    seen |= {("bit of nought", key if key in label else "channel") for key in sent if key not in modes}
    # the mantissas, and what the reference reads in them
    text = []
    for b in range(6):
        held, bits = {1: 0, 2: 0, 4: 0}, []
        for key, *_ in order:
            if key not in modes:
                bits.append(words.channel(baps[b][key], held, small))
            elif b == 0:
                bits.append(payload.take(baps[0][key], modes[key]))
        text.append("".join(bits))
    write = lambda size: frames.write(acmod, channels, lfe=fields.get("lfe"), remat=remat, ba=ba, csnr=csnr, mantissas=text, size=size, **kw)
    data, starts = write(4096)
    size = min(4096, (starts[-1]+len(text[-1])+7)//8//2*2+24)
    data, starts = write(size)
    yield f"frame {name} {size} {data.hex().rstrip('0')}"
    blocks = []
    for b in range(6):
        now = {key: None if b and key in modes else {"first": lo, "exp": exps[b][key], "hebap" if key in modes else "bap": baps[b][key]} for key, _, lo, _, _ in order}
        block = dict(fbw=[now[ch] for ch in range(len(ends))], chincpl=[int(bool(joint) and ch in joint["channels"]) for ch in range(len(ends))])
        if joint:
            block.update(cpl=now["cpl"], ecplinu=int(joint["kind"] == "ecpl"))
        if lfe:
            block["lfe"] = now["lfe"]
        blocks.append(block)
    whole = "".join(text)
    got = aht.frame(int(whole.ljust(-(-len(whole)//8)*8, "0"), 2).to_bytes(-(-len(whole)//8), "big"), 0, blocks,
                    [int(ch in modes) for ch in range(len(ends))], int("cpl" in modes), int("lfe" in modes))
    assert got["end_bit"] == len(whole)
    kinds = {key: kind for key, kind, *_ in order}
    values = {}
    for n, ((key, *_), c) in enumerate(zip(order, got["blocks"][0]["channels"])):
        if key in modes:
            values[key] = list(zip(*(across(row, h, g, e) for row, h, g, e in zip(c["bins"], baps[0][key], c["side"]["gains"], exps[0][key]))))
            if any(c["open_groups"].values()):
                seen.add(("a group open over", kinds[key]))
            left = {int(p) for p, open_ in c["open_groups"].items() if open_}
            if any(left & set(baps[0][x[0]]) for x in order[n+1:] if x[0] not in modes):
                seen.add(("a group that goes on after", kinds[key]))
            if len(modes) < len(order):
                seen.add(("beside others", kinds[key]))
            if 0 in baps[0][key] and key in dither or key == "cpl" and joint["kind"] == "cpl" and dither and 0 in baps[0][key]:
                seen.add(("dither", kinds[key]))
    seen |= {(what,) for what, on in (("rematrix", any(remat)), ("extension", spx)) if on}
    written, at = {}, 0
    for b, block in enumerate(got["blocks"]):
        yield f"block {starts[b]+block['end_bit']-at}"
        at = block["end_bit"]
        value = {key: values[key][b] if key in modes else [x["coefficient"] for x in c["bins"]] for (key, *_), c in zip(order, block["channels"])}
        value = {key: list(v) for key, v in value.items()}
        held = {key: [Span(v) for v in value[key]] if key in modes else [mantissa(v, p, e) for v, p, e in zip(value[key], baps[b][key], exps[b][key])] for key in value}
        yield from after(name, acmod, ends, order, exps[b], baps[b], value, held, {ch: int(ch in dither) for ch in range(len(ends))},
                         joint, spx, remat, modes, written)


def hybrid_frames():
    rng = random.Random(1023662)
    words, payload, seen = Words(rng), Payload(rng), set()

    def make(name, *a, **k):
        """Of 24 frames the one that has the most of what none has had. Nothing
        comes of one whose enhanced coupling the decoder allocates otherwise."""
        best = None
        for _ in range(24):
            had, new = set(payload.missing), set(seen)
            lines = list(hybrid_lines(name, rng, words, payload, new, *a, **k))
            if not lines:
                continue
            score = len(had-payload.missing)+len(new-seen), -sum(map(len, lines))
            if best is None or score > best[0]:
                best = score, lines, payload.missing, new
            payload.missing = had
        payload.missing = best[2]
        seen.update(best[3])
        return best[1]
    def powers(j):
        """Coordinates that are powers of two: a product has no more bits than the coefficient."""
        for f in j["of"].values():
            master, ex, ma = f["cplco"]
            f["cplco"] = (master, [min(e, 5) for e in ex], [0]*len(ma))
        return j
    yield from make("hybrid-gains", 3, [73, 73, 73], {0: 1, 1: 2, 2: 3, "lfe": 0}, {0: 30, 1: 34, 2: 34}, 31, lfe=True)
    yield from make("hybrid-long", 2, [73, 73], {0: 0, 1: 3}, {0: 38, 1: 18}, 44, remat=[0]*4, top=11)
    yield from make("hybrid-vectors", 3, [73, 73, 73], {1: 2, "lfe": 3}, {0: 7, 1: 24, 2: 7}, 17, lfe=True, dither=[1],
                    codes={0: 0, 1: 0, 2: 16}, top=24)
    j = powers(coupled(rng, 0, 0, [0, 1], joins=(1, 0)))
    yield from make("hybrid-coupling", 3, [37, 37, 73], {"cpl": 3}, {0: 7, 2: 7, "cpl": 20}, 26, lfe=True, joint=j, dither=[1], regions={"lfe": [3]})
    j = powers(coupled(rng, 0, 0, [0, 1], joins=(1, 1)))
    yield from make("hybrid-beside-coupling", 2, [37, 37], {1: 2}, {0: 7, 1: 12, "cpl": 6}, 24, joint=j, remat=[0, 0], regions={"cpl": [2]})
    j = enhanced(0, 73)
    yield from make("hybrid-enhanced", 2, [13, 13], {"cpl": 3}, {0: 8, 1: 5, "cpl": 20}, 24, joint=j, remat=[])
    yield from make("hybrid-rematrix", 2, [73, 73], {0: 1, 1: 3}, {0: 17, 1: 17}, 25, remat=[1, 1, 0, 1], alike=True)
    yield from make("hybrid-beside-rematrix", 2, [73, 73], {1: 2}, {0: 20, 1: 20}, 23, remat=[0, 1, 1, 0])
    s = extension(rng, 0, 0, 0, [0], 2, joins=None)
    yield from make("hybrid-extension", 1, [r.spx_begin(0)], {0: 0}, {0: 24}, 30, spx=s, top=8)
    yield from make("hybrid-plain", 2, [73, 73], {0: 1, 1: 2}, {0: 14, 1: 14}, 38, remat=[0]*4)
    wanted = {("no bit", k) for k in ("channel", "cpl", "lfe")} | {("frame strategies", v) for v in (False, True)}
    wanted |= {(what, kind) for what in ("a group open over", "beside others") for kind in ("fbw", "cpl", "ecpl", "lfe")}
    wanted |= {("a group that goes on after", kind) for kind in ("fbw", "cpl", "ecpl")}
    wanted |= {("dither", "fbw"), ("dither", "cpl"), ("rematrix",), ("extension",)}
    left = sorted(map(str, payload.missing | (wanted-seen)))
    assert not left, left


def reals(text):
    return struct.unpack(f">{len(text)//16}d", bytes.fromhex(text))


def same(old, new):
    """Whether two lines say the same, but for the C library's last bits."""
    a, b = old.split(" "), new.split(" ")
    if a[0] not in ("transform", "hybrid") or a[:-1] != b[:-1] or len(a[-1]) != len(b[-1]):
        return old == new
    if a[0] == "hybrid":
        near = 1e-15*max(1.0, sum(abs(int(v)) for v in a[3].split(","))/UNIT)
        return all(abs(x-y) <= near for x, y in zip(reals(a[-1]), reals(b[-1])))
    near = 4*math.ulp(max(1.0, math.fsum(map(abs, reals(a[3])))))
    return all(abs(x-y) <= near for x, y in zip(reals(a[-1]), reals(b[-1])))


def main():
    lines = [*table_lines(), *allocation_lines(), *transform_lines(), *all_frames(),
             *hybrid_table_lines(), *hybrid_allocation_lines(), *hybrid_transform_lines(), *hybrid_frames()]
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

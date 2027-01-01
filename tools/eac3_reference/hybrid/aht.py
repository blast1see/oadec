# The adaptive hybrid transform of E-AC-3, written like ../reference.py from the
# text of ETSI TS 102 366 V1.4.1 alone; neither this repository nor another
# decoder was to be opened. Do not bring it into line with the decoder.
"""ETSI TS 102 366 V1.4.1, E.2.4. Independent, stage-local AHT functions."""
from fractions import Fraction as F
import math
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT.parent))
try:
    import reference as prior
finally:
    sys.path.pop(0)

check, checked, require = prior.check, prior.checked, prior.require


BLOCKS = (1, 2, 3, 6)  # Table E.1.3


def eligibility(ahte, chexpstr=None, lfeexpstr=None, cplinu=None, cplstre=None,
                cplexpstr=None, frmchexpstr=None, frmcplexpstr=None,
                numblkscod=3, ahtinu=None, *, exponents_only=False):
    """E.1.2.3, E.2.4.2. Block-major expanded strategies or frame codes.
    Optional ahtinu contains just the transmitted bits, in wire order.
    """
    nb = BLOCKS[check(numblkscod, 3, "numblkscod")]
    check(ahte, int(nb == 6), "ahte")
    framed = frmchexpstr is not None
    if framed:
        require(nb == 6 and chexpstr is None and cplexpstr is None, "expstre")
        require(1 <= len(frmchexpstr) <= 5, "nfchans")
        chexpstr = list(zip(*(prior.frame_strategy(c) for c in frmchexpstr)))
    else:
        require(chexpstr is not None and frmcplexpstr is None, "expstre")
    require(len(chexpstr) == nb, "blocks")
    nf = check(len(chexpstr[0]), 5, "nfchans", 1)
    for row in chexpstr:
        checked(row, nf, 3, "chexpstr")
    require(all(chexpstr[0]), "chexpstr reuse in block 0")
    nch = [sum(s != 0 for s in col) for col in zip(*chexpstr)]
    nlfe = None
    if lfeexpstr is not None:
        checked(lfeexpstr, nb, 1, "lfeexpstr")
        require(lfeexpstr[0], "lfeexpstr reuse in block 0")
        nlfe = sum(lfeexpstr)
    ncpl = None
    use = [0]*nb if cplinu is None else checked(cplinu, nb, 1, "cplinu")
    count = sum(use)
    if cplstre is not None:
        checked(cplstre, nb, 1, "cplstre")
        require(cplstre[0] and nf >= 2, "cplstre[0] or nfchans")
        for b in range(1, nb):
            require(cplstre[b] or use[b] == use[b-1], "cplinu reuse")
    if count:
        require(cplstre is not None, "missing cplstre")
        if framed:
            cplexpstr = prior.frame_strategy(frmcplexpstr)
        require(cplexpstr is not None and len(cplexpstr) == nb, "cplexpstr")
        for b, on in enumerate(use):
            if on:
                check(cplexpstr[b], 3, "cplexpstr", int(b == 0 or not use[b-1]))
            elif not framed:
                require(cplexpstr[b] is None, "unexpected cplexpstr")
        if count == 6:
            ncpl = sum(bool(s or e) for s, e in zip(cplstre, cplexpstr))
            if exponents_only:
                ncpl = sum(e != 0 for e in cplexpstr)
    else:
        require(cplexpstr is None and frmcplexpstr is None, "unexpected cpl exponents")

    fields = []
    if ahte:
        if ncpl == 1:
            fields.append("cplahtinu")
        fields.extend(f"chahtinu[{i}]" for i, n in enumerate(nch) if n == 1)
        if nlfe == 1:
            fields.append("lfeahtinu")
        require(fields, "ahte without eligible channel")
    if ahtinu is not None:
        checked(ahtinu, len(fields), 1, "ahtinu")
        require(any(ahtinu) == bool(ahte), "ahte inconsistent with ahtinu")
    return dict(ncplblks=count, ncplregs=ncpl, nchregs=nch, nlferegs=nlfe,
                fields=fields, bits=len(fields))


# Tables E.2.1 and E.2.2. For VQ the width belongs to the complete six-tuple.
HEBAPTAB = (
    0, 1, 2, 3, 4, 5, 6, 7, 8, 8, 8, 8, 9, 9, 9, 10,
    10, 10, 10, 11, 11, 11, 11, 12, 12, 12, 12, 13, 13, 13, 13, 14,
    14, 14, 14, 15, 15, 15, 15, 16, 16, 16, 16, 17, 17, 17, 17, 18,
    18, 18, 18, 18, 18, 18, 18, 19, 19, 19, 19, 19, 19, 19, 19, 19)
WIDTH = (0, 2, 3, 4, 5, 7, 8, 9, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 16)
LEVELS = (None,)*8 + tuple(2**m-1 for m in WIDTH[8:])


def bit_allocation(**fields):
    """E.2.4.3.1. Preserve all intermediate arrays of 6.2.2."""
    result = prior.bit_allocation(**fields)
    if result["psd"] is None:
        return dict(result, address=None, hebap=[0]*len(result["bap"]))
    addr = []
    for k, p in enumerate(result["psd"], fields["first"]):
        band = prior.t.MASKTAB[k] - result["first_band"]
        addr.append(min(63, max(0, (p - result["mask_final"][band]) >> 5)))
    return dict(result, address=addr, hebap=[HEBAPTAB[a] for a in addr])


class _Bits:
    def __init__(self, data, start_bit):
        require(isinstance(data, bytes), "data")
        self.data = data
        self.pos = check(start_bit, len(data)*8, "start_bit")

    def read(self, width):
        require(self.pos + width <= 8*len(self.data), "short data")
        v = 0
        for i in range(self.pos, self.pos+width):
            v = 2*v + ((self.data[i//8] >> (7-i%8)) & 1)
        self.pos += width
        return v


# Tables E.2.3-4. Index by gaqmod, then by signalled digit.
GAINS = ((), (1, 2), (1, 4), (1, 2, 4))
LIMIT = (12, 12, 17, 17)


def _bins(hebap, first, mode):
    check(first, 252, "first")
    check(len(hebap), 253-first, "bin count", 1)
    checked(hebap, len(hebap), 19, "hebap")
    check(mode, 3, "gaqmod")
    return [0 if h <= 7 else 1 if h < LIMIT[mode] else -1 for h in hebap]


def side_info(data, start_bit, hebap, first=0, *, inactive_mode0=False,
              reject_triplet=False):
    """E.2.4.2, E.2.4.4.2. Starts on the two mode bits."""
    bits = _Bits(data, start_bit)
    mode = bits.read(2)
    flags = _bins(hebap, first, mode)
    if inactive_mode0 and mode == 0:
        flags = [0 if h <= 7 else -1 for h in hebap]
    indices = [k for k, flag in enumerate(flags, first) if mode and flag == 1]
    n = len(indices)
    sections = (n+2)//3 if mode == 3 else n
    words, digits, decoded = [], [], []
    for _ in range(sections):
        w = bits.read(5 if mode == 3 else 1)
        words.append(w)
        group = [w//9, w%9//3, w%3] if mode == 3 else [w]
        for d in group:
            digits.append(d)
            decoded.append(None if d >= len(GAINS[mode]) or (reject_triplet and w > 26)
                           else GAINS[mode][d])
    gains = [1 if h >= 8 else None for h in hebap]
    for k, gain in zip(indices, decoded):
        gains[k-first] = gain
    return dict(gaqmod=mode, gaqbin=flags, activegaqbins=flags.count(1),
                gain_bins=indices, gaqsections=sections, words=words, digits=digits,
                padding=decoded[n:], gains=gains, gain_bits=bits.pos-start_bit-2,
                bits=bits.pos-start_bit, end_bit=bits.pos)


# Table E.2.6, rows (x >= 0, x < 0) for each hebap starting at 8.
# Columns (a,b) for G=1,2,4. Dashes denote the printed N/A.
REMAP = tuple(tuple(None if s == "-" else int(s, 16) for s in row.split())
              for row in """
1249 0000 d555 4000 edb7 2000
1249 0000 d555 eaab edb7 fb6e
0889 0000 c925 4000 e666 2000
0889 0000 c925 d249 e666 eccd
0421 0000 c444 4000 e319 2000
0421 0000 c444 c889 e319 e632
0208 0000 c211 4000 e186 2000
0208 0000 c211 c421 e186 e30c
0102 0000 c104 4000 e0c2 2000
0102 0000 c104 c208 e0c2 e183
0081 0000 c081 4000 e060 2000
0081 0000 c081 c102 e060 e0c1
0040 0000 c040 4000 e030 2000
0040 0000 c040 c081 e030 e060
0020 0000 c020 4000 e018 2000
0020 0000 c020 c040 e018 e030
0010 0000 c010 4000 e00c 2000
0010 0000 c010 c020 e00c e018
0008 0000 - - - -
0008 0000 - - - -
0002 0000 - - - -
0002 0000 - - - -
0000 0000 - - - -
0000 0000 - - - -
""".strip().splitlines())


def _signed(u, width):
    return u - (1 << width) if u >= (1 << (width-1)) else u


def _q15(u):
    return F(_signed(u, 16), 32768)


def _load_vq():
    books = {h: [] for h in range(1, 8)}
    for line in (ROOT / "vq.txt").read_text(encoding="ascii").splitlines():
        h, i, *words = line.split()
        book = books[int(h)]
        require(len(book) == int(i) and len(words) == 6, "VQ index")
        book.append(tuple(int(x, 16) for x in words))
    for h, book in books.items():
        require(len(book) == (1 << WIDTH[h]), "VQ size")
    return books


VQ = _load_vq()


def _scalar(bits, h, gain, exact_steps, full_negative):
    m = WIDTH[h]
    n = m - {1: 0, 2: 1, 4: 2}[gain]
    head = bits.read(n)
    tag = None
    if gain > 1 and head != 1 << (n-1):
        return dict(kind="small", code=head, tag=None, width=n,
                    value=F(_signed(head, n), (1 << (n-1))*gain))
    if gain > 1:
        tag = head
        n = m-1 if gain == 2 else m
        code = bits.read(n)
    else:
        code = head
    signed = _signed(code, n)
    x = F(signed, 1 << (n-1))
    if gain == 1 and x == -1 and not full_negative:
        value = None
    elif exact_steps:
        if gain == 1:
            value = F(2*signed, LEVELS[h])
        else:
            step = F(1, (1 << (m-1))-1) if gain == 2 else F(3, (1 << (m+1))-2)
            value = F(1, gain)+step*signed if x >= 0 else -F(1, gain)+step*(signed+1)
    else:
        row = REMAP[2*(h-8) + int(x < 0)]
        col = {1: 0, 2: 2, 4: 4}[gain]
        a, b = map(_q15, row[col:col+2])
        value = x + a*x + b
    return dict(kind="scalar" if gain == 1 else "large", code=code, tag=tag,
                width=n, value=value)


def mantissas(data, start_bit, hebap, exp, gaqmod, gains, first=0, dithflag=0,
              dither=(), *, raw_vq=False, full_negative=False, exact_steps=False,
              zero_hebap=False):
    """E.2.4.4. Read pre_mant in bin-major order. scaled is a diagnostic,
    not an input to the inverse DCT. gains is the array from side_info.
    """
    bits = _Bits(data, start_bit)
    flags = _bins(hebap, first, gaqmod)
    checked(exp, len(hebap), 24, "exp")
    require(len(gains) == len(hebap), "gains")
    dith = [dithflag]*6 if type(dithflag) is int else dithflag
    checked(dith, 6, 1, "dithflag")
    require(len(dither) == sum(dith)*hebap.count(0), "dither count")
    noise = iter(map(prior.rational, dither))
    result = []
    for i, (h, e, gain) in enumerate(zip(hebap, exp, gains)):
        start = bits.pos
        if h < 8:
            require(gain is None, "gain on zero or VQ")
            if h == 0:
                values = [next(noise) if flag else F(0) for flag in dith]
                require(all(abs(x) <= 1 for x in values), "dither range")
                if zero_hebap:
                    values = [F(0)]*6
                code = None
            else:
                code = bits.read(WIDTH[h])
                values = [F(_signed(u, 16)) if raw_vq else _q15(u) for u in VQ[h][code]]
            pre = [dict(kind="vq" if h else "zero", code=code, tag=None,
                        width=WIDTH[h], value=v) for v in values]
        else:
            allowed = GAINS[gaqmod] if gaqmod and flags[i] == 1 else (1,)
            require(type(gain) is int and gain in allowed, "GAQ gain")
            pre = [_scalar(bits, h, gain, exact_steps, full_negative) for _ in range(6)]
        for item in pre:
            v = item["value"]
            item["scaled"] = None if v is None else v/(1 << e)
        result.append(dict(bin=first+i, pre=pre, bits=bits.pos-start, end_bit=bits.pos))
    return dict(bins=result, bits=bits.pos-start_bit, end_bit=bits.pos)


def transform(pre, exp, hebap=None, *, dither_after=False):
    """E.2.4.5. X[k,j] -> C[k,m] for one k, then apply its common exponent."""
    check(exp, 24, "exp")
    require(len(pre) == 6, "six AHT values")
    require(all(type(x) in (float, F, str, int) for x in pre), "AHT value")
    x = [float(F(v)) if isinstance(v, str) else float(v) for v in pre]
    require(all(math.isfinite(v) for v in x), "non-finite input")
    if hebap is not None:
        check(hebap, 19, "hebap")
    if dither_after and hebap == 0:
        return dict(C=x, coefficients=[v/(1 << exp) for v in x])
    root = math.sqrt(2.0)
    r = [1/root] + [1.0]*5
    c = [root * sum(r[j]*x[j]*math.cos(j*(2*m+1)*math.pi/12) for j in range(6))
         for m in range(6)]
    require(all(math.isfinite(v) for v in c), "non-finite result")
    return dict(C=c, coefficients=[v/(1 << exp) for v in c])


def _schedule(blocks, chahtinu, cplahtinu, lfeahtinu):
    """E.1.2.4. A None slot records the -1 state in blocks 1 through 5."""
    require(len(blocks) == 6, "six blocks")
    nf = check(len(chahtinu), 5, "nfchans", 1)
    checked(chahtinu, nf, 1, "chahtinu")
    check(cplahtinu, 1, "cplahtinu")
    check(lfeahtinu, 1, "lfeahtinu")
    lfe = "lfe" in blocks[0]
    require(lfe or not lfeahtinu, "LFE absent")
    saved = {}
    for b, block in enumerate(blocks):
        members = checked(block.get("chincpl", [0]*nf), nf, 1, "chincpl")
        coupled = any(members)
        enhanced = check(block.get("ecplinu", 0), int(coupled), "ecplinu")
        require(len(block["fbw"]) == nf and lfe == ("lfe" in block), "channel count")
        require(coupled == ("cpl" in block) and sum(members) != 1, "coupling")
        if cplahtinu:
            require(coupled and members == blocks[0]["chincpl"]
                    and enhanced == blocks[0].get("ecplinu", 0), "AHT coupling change")
        order = []
        for ch, channel in enumerate(block["fbw"]):
            order.append((f"ch{ch}", chahtinu[ch], channel))
            if coupled and ch == members.index(1):
                order.append(("cpl", cplahtinu, block["cpl"]))
        if lfe:
            order.append(("lfe", lfeahtinu, block["lfe"]))
        for name, aht, fields in order:
            require((fields is None) == bool(b and aht), "AHT field presence")
            if fields is None:
                continue
            first = fields.get("first", 0)
            kind = name if name in ("cpl", "lfe") else "fbw"
            if kind == "cpl" and enhanced:
                kind = "ecpl"
            pointers = fields["hebap" if aht else "bap"]
            prior.bin_count(kind, first, first+len(pointers)-1)
            require(len(pointers) == len(fields["exp"]), "exponent count")
            if kind != "fbw":
                require(not fields.get("dithflag", 0), "dither outside independent channel")
            saved[name] = fields
        for ch, member in enumerate(members):
            if member:
                require(len(saved[f"ch{ch}"]["exp"]) == saved["cpl"]["first"], "coupling start")
        yield order


def frame(data, start_bit, blocks, chahtinu, cplahtinu=0, lfeahtinu=0, *,
          reset_at_aht=False, reject_group=False, inactive_mode0=False, reject_triplet=False,
          raw_vq=False, full_negative=False, exact_steps=False, zero_hebap=False):
    """E.1.2.4. Concatenated mantissa payloads only, without intervening headers."""
    pos = _Bits(data, start_bit).pos
    wire = "".join(f"{v:08b}" for v in data)
    result = []
    for order in _schedule(blocks, chahtinu, cplahtinu, lfeahtinu):
        ordinary, noise, prefix = [], [], ""
        groups = {}
        channels = []
        for name, aht, fields in order:
            event = dict(channel=name, start_bit=pos, before=groups)
            if fields is None:
                event.update(kind="already_read")
            elif aht:
                h = fields["hebap"]
                first = fields.get("first", 0)
                info = side_info(data, pos, h, first, inactive_mode0=inactive_mode0,
                                 reject_triplet=reject_triplet)
                event.update(kind="aht", side=info)
                if any(g is None and v >= 8 for g, v in zip(info["gains"], h)):
                    # No length can be determined for an undefined gain.
                    event.update(end_bit=None, open_groups=groups)
                    result.append(dict(channels=channels+[event], end_bit=None))
                    return dict(blocks=result, end_bit=None, undefined_gain=True)
                mant = mantissas(data, info["end_bit"], gaqmod=info["gaqmod"],
                                 gains=info["gains"], raw_vq=raw_vq, full_negative=full_negative,
                                 exact_steps=exact_steps, zero_hebap=zero_hebap, **fields)
                event.update(bins=mant["bins"])
                pos = mant["end_bit"]
                if reset_at_aht:
                    ordinary, noise, prefix, groups = [], [], "", {}
            else:
                # Replay this block's ordinary fields on their own contiguous
                # bits. The earlier reference owns all three pending queues.
                ch = dict(first=0, dithflag=0)
                ch.update(fields)
                noise.extend(ch.pop("dither", ()))
                ordinary.append(ch)
                segment = prefix + wire[pos:]
                pad = -len(segment) % 8
                buf = int(segment or "0", 2).to_bytes((len(segment)+pad)//8, "big")
                decoded = prior.mantissas(buf, pad, [ordinary], noise, reject_group=reject_group)
                current = decoded["blocks"][0]["channels"][-1]
                used = current["end_bit"] - pad
                pos += used - len(prefix)
                prefix = segment[:used]
                groups = current["open_groups"]
                event.update(kind="ordinary", bins=current["bins"])
            event.update(open_groups=groups, end_bit=pos)
            channels.append(event)
        result.append(dict(channels=channels, open_groups=groups, end_bit=pos))
    return dict(blocks=result, end_bit=pos)


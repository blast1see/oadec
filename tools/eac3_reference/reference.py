# The stages of an AC-3 and E-AC-3 decode, written from the text of ETSI TS 102
# 366 V1.4.1 alone, without access to this repository or to another decoder. It
# is here to be compared with the decoder: do not bring the two into line by
# changing this file. README.md has how it came about.
"""Independent single-stage functions. Bin endpoints are inclusive."""
from fractions import Fraction as F
import math
import tables as t


def require(test, field):
    if not test:
        raise ValueError(field)


def check(v, hi, field, lo=0):
    require(type(v) is int and lo <= v <= hi, field)
    return v


def checked(values, n, hi, name):
    require(isinstance(values, (list, tuple)) and len(values) == n, name)
    return [check(v, hi, name) for v in values]


def rational(v):
    require(type(v) in (int, F, str), "exact fraction")
    return F(v)


def frame_strategy(code):
    """E.1.3.2.12-13. Same rows for frmcplexpstr and frmchexpstr."""
    return list(map(int, t.FRAME[check(code, 31, "frame exponent code")]))


def ecpl_start(code):
    check(code, 15, "ecplbegf")
    return t.ECPL[2*code if code < 3 else code+2 if code < 13 else 2*code-10]


def bin_count(kind, first, last):
    check(first, 252, "first")
    end = check(last, 252, "last", first) + 1
    if kind == "lfe":
        ok = first == 0 and end == 7
    elif kind == "fbw":
        ok = first == 0 and (end in range(73, 254, 3) or end in range(13, 74, 12))
    elif kind == "cpl":
        ok = first in range(37, 218, 12) and end in range(49, 254, 12)
    elif kind == "ecpl":
        ok = first in map(ecpl_start, range(16)) and end in t.ECPL[5:]
    else:
        raise ValueError("kind")
    require(ok, "channel range")
    return end - first


def exponents(kind, first, last, strategy, absexp=None, gexp=(), previous=None, *,
              printed_m2=False):
    """6.1.3. absexp is the transmitted four-bit field."""
    n = bin_count(kind, first, last)
    check(strategy, 1 if kind == "lfe" else 3, "strategy")
    if strategy == 0:
        require(absexp is None and len(gexp) == 0, "fields on reuse")
        exp = checked(previous, n, 24, "previous")
        groups = absolute_bits = 0
    else:
        coupled = kind in ("cpl", "ecpl")
        acc = check(absexp, 12 if coupled else 15, "absexp") << int(coupled)
        exp = [] if coupled else [acc]
        size = 1 << (strategy-1)
        groups = (n - len(exp) + 3*(size-1)) // (3*size)
        absolute_bits = 4
        for word in checked(gexp, groups, 124, "gexp"):
            digits = (word//25, word%25//5, word%5)
            for m in digits:
                acc += digits[1] if printed_m2 else m-2
                if len(exp) < n:
                    check(acc, 24, "decoded exponent")
                exp.extend([acc]*size)
    return dict(exp=exp[:n], groups=groups, absolute_bits=absolute_bits,
                group_bits=groups*7, bits=absolute_bits+groups*7)


def delta_bands(deltbae, deltnseg, deltoffst, deltlen, deltba, kind):
    """6.2.2.6. Reuse receives the saved fields, including the count code."""
    check(deltbae, 2, "deltbae")
    if deltbae == 2:
        require(deltnseg is None and not (deltoffst or deltlen or deltba), "unused DBA")
        return []
    require(kind != "lfe", "LFE delta")
    count = check(deltnseg, 7, "deltnseg")+1
    band = 0
    changes = []
    for skip, length, code in zip(checked(deltoffst, count, 31, "deltoffst"),
                                  checked(deltlen, count, 15, "deltlen"),
                                  checked(deltba, count, 7, "deltba")):
        band += skip
        require(band+length <= 50, "delta expansion")
        delta = (code - (3 if code >= 4 else 4)) << 7
        changes.extend((j, delta) for j in range(band, band+length))
        band += length
    return changes


def bit_allocation(kind, first, last, exp, fscod, sdcycod, fdcycod, sgaincod,
                   dbpbcod, floorcod, csnroffst, fsnroffst, fgaincod,
                   cplfleak=None, cplsleak=None, deltbae=2, deltnseg=None,
                   deltoffst=(), deltlen=(), deltba=(), block_fine=None, *,
                   additive_snr=False, relative_delta=False, byte_storage=False,
                   unconditional_lowcomp=False, zero_next=False):
    """6.2.2, in order. Band arrays begin at first_band."""
    n = bin_count(kind, first, last)
    checked(exp, n, 24, "exp")
    check(fscod, 2, "fscod")
    check(csnroffst, 63, "csnroffst")
    check(fsnroffst, 15, "fsnroffst")
    if block_fine is None:
        require(csnroffst or fsnroffst, "block_fine required for zero local offsets")
        block_fine = [fsnroffst]
    require(1 <= len(block_fine) <= 7, "block_fine length")
    checked(block_fine, len(block_fine), 15, "block_fine")
    require(fsnroffst in block_fine, "missing local fine offset")
    changes = delta_bands(deltbae, deltnseg, deltoffst, deltlen, deltba, kind)

    def store(a):
        return ((a+128) % 256)-128 if byte_storage else a

    sd = store(t.SLOWDEC[check(sdcycod, 3, "sdcycod")])
    fd = store(t.FASTDEC[check(fdcycod, 3, "fdcycod")])
    sg = store(t.SLOWGAIN[check(sgaincod, 3, "sgaincod")])
    fg = store(t.FASTGAIN[check(fgaincod, 7, "fgaincod")])
    knee = store(t.DBPB[check(dbpbcod, 3, "dbpbcod")])
    floor = t.FLOOR[check(floorcod, 7, "floorcod")]
    floor = store(floor-65536 if floor >= 32768 else floor)
    if first:
        fast = store((check(cplfleak, 7, "cplfleak") << 8) + 768)
        slow = store((check(cplsleak, 7, "cplsleak") << 8) + 768)
    else:
        require(cplfleak is None and cplsleak is None, "unexpected leak")
    start, stop = t.MASKTAB[first], t.MASKTAB[last]+1
    if not (csnroffst or any(block_fine)):
        return dict(first_band=start, psd=None, bndpsd=None, excite=None,
                    excite_knee=None, mask=None, mask_delta=None, mask_final=None,
                    bap=[0]*n)
    coarse = csnroffst - 15
    snr = store((((coarse << 4) + fsnroffst) if additive_snr else
                 (coarse << (4+fsnroffst))) << 2)
    psd = [store(3072 - (e << 7)) for e in exp]
    bands = range(start, stop)
    p = [0]*50
    exc = [0]*50
    for j in bands:
        lo = max(first, t.BNDTAB[j])
        hi = min(last+1, t.BNDTAB[j]+t.BNDSZ[j])
        v = psd[lo-first]
        for k in range(lo+1, hi):
            w = psd[k-first]
            addr = min(abs(store(v-w)) >> 1, 255)
            v = store(max(v, w) + t.LATAB[addr])
        p[j] = v

    def comp(a, j):
        if j >= 20:
            return store(max(0, a-128))
        if j+1 == stop and (kind == "lfe" or not zero_next):
            return a
        if (j < 7 and unconditional_lowcomp) or p[j]+256 == p[j+1]:
            return store(384 if j < 7 else 320)
        return store(max(0, a-64)) if p[j] > p[j+1] else a

    begin = start
    if start == 0:
        low = 0
        for j in range(7):
            low = comp(low, j)
            fast, slow = store(p[j]-fg), store(p[j]-sg)
            exc[j] = store(fast-low)
            if 2 <= j < stop-1 and p[j] <= p[j+1]:
                break
        for j in range(j+1, min(stop, 22)):
            low = comp(low, j)
            fast = store(max(store(fast-fd), p[j]-fg))
            slow = store(max(store(slow-sd), p[j]-sg))
            exc[j] = store(max(fast-low, slow))
        begin = 22
    for j in range(begin, stop):
        fast = store(max(store(fast-fd), p[j]-fg))
        slow = store(max(store(slow-sd), p[j]-sg))
        exc[j] = max(fast, slow)
    raised = [store(exc[j]+(max(0, knee-p[j]) >> 2)) for j in bands]
    mask = [max(x, store(t.HTH[j][fscod])) for j, x in zip(bands, raised)]
    adjusted = mask.copy()
    for j, delta in changes:
        if relative_delta:
            j += start
        if start <= j < stop:
            adjusted[j-start] = store(adjusted[j-start] + delta)
    final = []
    for m in adjusted:
        m = store(store(m-snr)-floor)
        final.append(store((max(0, m) & 0x1fe0) + floor))
    bap = [t.BAPTAB[min(63, max(0, (v-final[t.MASKTAB[k]-start]) >> 5))]
           for k, v in enumerate(psd, first)]
    return dict(first_band=start, psd=psd, bndpsd=p[start:stop], excite=exc[start:stop],
                excite_knee=raised, mask=mask, mask_delta=adjusted, mask_final=final, bap=bap)


def quantized(bap, code):
    """6.3.2-3, Tables 6.19-23. None denotes an undefined digit."""
    check(bap,15,"bap",1)
    check(code, (1 << t.BITS[bap])-1, "code")
    levels = t.LEVELS[bap]
    if code >= levels:
        return None
    if bap <= 5:
        return F(2*code+1-levels, levels)
    return F(code if code < levels//2 else code-levels, levels//2)


def mantissas(data, start_bit, blocks, dither=(), *, reject_group=False):
    """6.3. Blocks are lists of channels in coding order. Each channel
    has first, exp, bap and dithflag. Groups persist only inside one block.
    """
    require(isinstance(data, bytes), "data")
    pos = check(start_bit, len(data)*8, "start_bit")
    di = 0

    def read(width):
        nonlocal pos
        require(pos+width <= len(data)*8, "short mantissa data")
        end = pos+width
        value = int.from_bytes(data[pos//8:(end+7)//8], "big")
        pos = end
        return (value >> (-end % 8)) & ((1 << width)-1)

    result = []
    require(blocks, "no blocks")
    for block in blocks:
        require(1 <= len(block) <= 7, "channel count")
        pending = {1: [], 2: [], 4: []}
        channels = []
        for channel in block:
            first = check(channel["first"], 252, "first")
            n = check(len(channel["bap"]), 253-first, "bin count", 1)
            baps = checked(channel["bap"], n, 15, "bap")
            exps = checked(channel["exp"], n, 24, "exp")
            flag = check(channel["dithflag"], 1, "dithflag")
            bins = []
            for k, (b, e) in enumerate(zip(baps, exps), first):
                word = code = None
                if b in pending:
                    if not pending[b]:
                        word = read(t.BITS[b])
                        base = t.LEVELS[b]
                        digits = [word]
                        for _ in range(t.COUNT[b]-1):
                            digits[:1] = divmod(digits[0], base)
                        pending[b] = [(word, digit) for digit in digits]
                    word, code = pending[b].pop(0)
                    valid = word < t.LEVELS[b]**t.COUNT[b]
                    value = None if reject_group and not valid else quantized(b, code)
                elif b:
                    code = word = read(t.BITS[b])
                    value = quantized(b, code)
                    valid = value is not None
                else:
                    value, valid = F(0), True
                    if flag:
                        require(di < len(dither), "missing dither")
                        value = rational(dither[di])
                        require(abs(value) <= 1, "dither")
                        di += 1
                bins.append(dict(bin=k, word=word, code=code, word_defined=valid,
                                 mantissa=value, coefficient=None if value is None else value/(1 << e)))
            state = {str(b): list(q) for b, q in pending.items() if q}
            channels.append(dict(bins=bins, open_groups=state, end_bit=pos))
        result.append(dict(channels=channels, open_groups=state, end_bit=pos))
    require(di == len(dither), "excess dither")
    return dict(blocks=result, end_bit=pos)


def spx_begin(code):
    check(code, 7, "spxbegf")
    return 25 + 12*(code+2 if code < 6 else 2*code-3)


def rematrix(left, right, last_left, last_right, rematstr, rematflg=(), previous=None,
             cplinu=0, cplbegf=None, ecplinu=0, ecplbegf=None, spxinu=0, spxbegf=None):
    """6.5 and E.2.3.2. Preserve any supplied tail outside the active region."""
    check(cplinu, 1, "cplinu")
    check(ecplinu, cplinu, "ecplinu")
    check(spxinu, 1, "spxinu")
    check(rematstr, 1, "rematstr")
    require((cplbegf is not None) == bool(cplinu and not ecplinu), "cplbegf presence")
    require((ecplbegf is not None) == bool(ecplinu), "ecplbegf presence")
    require((spxbegf is not None) == bool(spxinu), "spxbegf presence")
    limit = spx_begin(spxbegf) if spxinu else 253
    if ecplinu:
        end = ecpl_start(ecplbegf)
        count = min(ecplbegf, 3) if ecplbegf < 5 else 4
    elif cplinu:
        end = 37+12*check(cplbegf, 15, "cplbegf")
        count = 2 if cplbegf == 0 else 3 if cplbegf < 3 else 4
    else:
        end = limit
        count = 3 if spxinu and spxbegf < 2 else 4
    require(not cplinu or end < limit, "empty coupling region")
    if rematstr:
        flags = checked(rematflg, count, 1, "rematflg")
    else:
        require(not rematflg and previous is not None and count <= len(previous) <= 4,
                "missing flag history")
        flags = checked(previous, len(previous), 1, "previous")[:count]
    for channel, last in ((left,last_left), (right,last_right)):
        bin_count("fbw", 0, last)
        require(last < len(channel) <= 256, "channel length")
    l, r = list(map(rational, left)), list(map(rational, right))
    stop = min(last_left+1, last_right+1, end)
    bands = []
    for flag, lo, hi in zip(flags, (13,25,37,61), (25,37,61,253)):
        hi = min(hi, stop)
        bands.append([lo,hi-1] if lo < hi else None)
        if flag:
            for k in range(lo, hi):
                l[k], r[k] = l[k]+r[k], l[k]-r[k]
    return dict(left=l, right=r, rematflg=flags, bands=bands)


WINDOW = tuple(v/100000 for v in t.WINDOW)


def floats(data, n, label):
    require(len(data) == n, label)
    a = list(map(float, data))
    require(all(map(math.isfinite, a)), label)
    return a


def _rotate_and_sum(X, short, alias):
    # 6.9.4 steps 2, 3 and 4. N is always 512.
    m = 64 if short else 128
    phase = []
    Z = []
    for k in range(m):
        a = 2*math.pi*(8*k+1)/((4 if short else 8)*512)
        phase.append(complex(-math.cos(a), -math.sin(a)))
        Z.append(complex(X[2*m-2*k-1], X[2*k]) * phase[k])
    z = Z if alias else [0j]*m
    for n in range(m):
        z[n] = 0j
        for k in range(m):
            a = (16 if short else 8)*math.pi*k*n/512
            z[n] += Z[k] * complex(math.cos(a), math.sin(a))
    return [z[n]*phase[n] for n in range(m)]


def inverse_transform(coefficients, blksw, delay=None, *, short_alias=False,
                      literal_n=False, fractional_limit=False):
    """6.9.4. Return one or two complex sequences as lists of [real, imag]."""
    check(blksw, 1, "blksw")
    X = floats(coefficients, 256, "coefficients")
    old = [0.0]*256 if delay is None else floats(delay, 256, "delay")
    if blksw and literal_n:
        raise ValueError("short loop n < n/8 produces no samples")
    # Step 1, then 2 through 4 for each transform
    parts = [X[::2], X[1::2]] if blksw else [X]
    ys = [_rotate_and_sum(part, blksw, blksw and short_alias) for part in parts]
    # Step 5
    x = [0.0]*512
    w = WINDOW
    if not blksw:
        y = ys[0]
        for n in range(64):
            i = 2*n
            x[i] = -y[64+n].imag*w[i]
            x[i+1] = y[63-n].real*w[i+1]
            x[128+i] = -y[n].real*w[128+i]
            x[129+i] = y[127-n].imag*w[129+i]
            x[256+i] = -y[64+n].real*w[255-i]
            x[257+i] = y[63-n].imag*w[254-i]
            x[384+i] = y[n].imag*w[127-i]
            x[385+i] = -y[127-n].real*w[126-i]
    else:
        a, b = ys
        for n in range(64):
            i = 2*n
            x[i] = -a[n].imag*w[i]
            x[i+1] = a[63-n].real*w[i+1]
            x[128+i] = -a[n].real*w[128+i]
            x[129+i] = a[63-n].imag*w[129+i]
            x[256+i] = -b[n].real*w[255-i]
            x[257+i] = b[63-n].imag*w[254-i]
            x[384+i] = b[n].imag*w[127-i]
            x[385+i] = -b[63-n].real*w[126-i]
    # Step 6
    raw = [2*(x[i]+old[i]) for i in range(256)]
    top = math.nextafter(1.0, 0.0) if fractional_limit else 1.0
    return dict(y=[[[v.real,v.imag] for v in part] for part in ys], x=x, delay=x[256:],
                pcm_before=raw, pcm=[max(-1.0,min(top,v)) for v in raw])


def _bands(count, joins):
    sizes = [12]
    for join in checked(joins, count-1, 1, "band structure"):
        if join:
            sizes[-1] += 12
        else:
            sizes.append(12)
    return sizes


def _coordinates(n, master, exps, mant, bits):
    check(master, 3, "master")
    top = 1 << bits
    result = []
    for e, m in zip(checked(exps,n,15,"coordinate exponent"),
                    checked(mant,n,top-1,"coordinate mantissa")):
        v = F(m,top) if e == 15 else F(m+top,2*top)
        result.append(v/(1 << (e+3*master)))
    return result


def coupling(cplbegf, cplendf, cplmant, channels, cplbndstrc=None,
             phsflg=None, *, phase_per_subband=False, absolute_default=False):
    """6.4. Reconstruct each participating channel's coupling slice.
    A non-null phase array signals stereo, left then right.
    """
    check(cplbegf, 15, "cplbegf")
    check(cplendf, 15, "cplendf", -2)
    count = cplendf+3-cplbegf
    require(count > 0 and len(cplmant) == 12*count, "coupled bins")
    require(2 <= len(channels) <= 5, "participating channels")
    if cplbndstrc is None:
        base = cplbegf if absolute_default else 0
        cplbndstrc = t.CPL_DEFAULT[base+1:base+count]
    sizes = _bands(count, cplbndstrc)
    n = len(sizes)
    if phsflg is not None:
        require(len(channels)==2, "stereo phase")
        checked(phsflg, count if phase_per_subband else n, 1, "phsflg")
    common = list(map(rational,cplmant))
    output = []
    for ch, fields in enumerate(channels):
        coords = _coordinates(n,fields["mstrcplco"],fields["cplcoexp"],fields["cplcomant"],4)
        values = []
        for b, width in enumerate(sizes):
            for _ in range(width):
                i = len(values)
                value = common[i]*coords[b]*8
                if ch == 1 and phsflg is not None and phsflg[i//12 if phase_per_subband else b]:
                    value = -value
                values.append(value)
        output.append(dict(cplco=coords, chmant=values))
    return dict(first=37+12*cplbegf, sizes=sizes, channels=output)


def spx_end(code):
    check(code,7,"spxendf")
    return 25+12*(code+5 if code < 3 else 2*code+3)


def spectral_extension(tc, spxstrtf, spxbegf, spxendf, spxblnd, mstrspxco,
                       spxcoexp, spxcomant, noise, spxbndstrc=None, spxattencod=None,
                       *, literal_notch=False, internal_notches=False):
    """E.2.6. One participating channel, using effective fields and external noise."""
    start = 25+12*check(spxstrtf,3,"spxstrtf")
    first = spx_begin(spxbegf)
    end = spx_end(spxendf)
    require(start < first < end, "SPX ranges")
    check(spxblnd,31,"spxblnd")
    require(first <= len(tc) <= 256, "tc length")
    signal = floats(tc,len(tc),"tc") + [0.0]*max(0,end-len(tc))
    samples = floats(noise,end-first,"noise")
    if spxbndstrc is None:
        spxbndstrc = t.SPX_DEFAULT[(first-25)//12+1:(end-25)//12]
    sizes = _bands((end-first)//12, spxbndstrc)
    coords = _coordinates(len(sizes),mstrspxco,spxcoexp,spxcomant,2)
    # E.2.6.4.1. A whole-band restart precedes the bin-level wrap test.
    wraps, origins, points = [], [], [first]
    read = start
    write = first
    for width in sizes:
        wrap = read+width > first
        wraps.append(int(wrap))
        if wrap:
            read = start
            if write != first:
                points.append(write)
        for _ in range(width):
            if read == first:
                read = start
                if internal_notches:
                    points.append(write)
            signal[write] = signal[read]
            origins.append(read)
            read += 1
            write += 1
    translated = signal[first:end]
    # E.2.6.4.2.1-2.2. Measure energy before applying the notch.
    rms, nb, sb = [], [], []
    pos = first
    for width in sizes:
        ratio = min(1.0,max(0.0,(pos+0.5*width)/end-spxblnd/32))
        nb.append(math.sqrt(ratio))
        sb.append(math.sqrt(1-ratio))
        accum = 0.0
        for x in signal[pos:pos+width]:
            accum += x*x
        rms.append(math.sqrt(accum/width))
        pos += width
    if spxattencod is not None:
        atten = t.ATTEN[check(spxattencod,31,"spxattencod")]
        if literal_notch:
            raise ValueError("notch binindex is undefined")
        for center in points:
            for k, index in enumerate((0,1,2,1,0),center-2):
                signal[k] *= atten[index]
    filtered = signal[first-2:end]
    pos = first
    blended = []
    for b, width in enumerate(sizes):
        scale = rms[b]*nb[b]
        for _ in range(width):
            value = signal[pos]*sb[b]+samples[pos-first]*scale
            blended.append(value)
            signal[pos] = value*float(coords[b])*32
            pos += 1
    return dict(first=first, last=end-1, sizes=sizes, wrapflag=wraps, origins=origins,
                translated=translated, nblendfact=nb, sblendfact=sb, rmsenergy=rms,
                filtered=filtered, blended=blended, spxco=coords, tc=signal)


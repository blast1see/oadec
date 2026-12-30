"""Writes short E-AC-3 syncframes around the inputs of the stages.

Not part of the independent reference: written with the decoder at hand, from
the syntax of ETSI TS 102 366 V1.4.1 clauses E.1.2.1 to E.1.2.4. A frame is an
independent substream of one block, or of two where the second sends nothing
but its mantissas and reuses the rest. The error check is left at nought: the
frames are for a parser of frames, not for a decoder of streams.
"""


def write(acmod, channels, lfe=None, fscod=0, cpl=None, ecpl=None, spx=None, remat=(),
          ba=(0, 0, 0, 0, 0), csnr=0, mantissas=("",), size=4096):
    """One frame. A channel is a dict of `strategy`, `absexp`, `gexp`, and where
    they are not the default `chbwcod`, `blksw`, `dithflag`, `fsnr`, `fgain`,
    `dba` (deltoffst, deltlen, deltba) and `spxattencod`. `lfe` has the first
    three and `fsnr`, `fgain`. `cpl` and `ecpl` have those of the coupling
    channel, its leaks and its strategy; `spx` the strategy of the extension.
    `mantissas` has the bits of each block, "0" and "1". Gives the frame and
    the bit at which the mantissas of each block begin.
    """
    blocks = len(mantissas)
    assert blocks in (1, 2)
    starts = []
    bits = []

    def put(value, width):
        if not width:
            return
        assert 0 <= value < 1 << width, (value, width)
        bits.append(f"{value:0{width}b}")

    joint = cpl or ecpl
    # E.1.2.1 and E.1.2.2
    put(0x0b77, 16)
    put(0, 2+3)
    put(size//2-1, 11)
    put(fscod, 2)
    put(blocks-1, 2)            # numblkscod
    put(acmod, 3)
    put(int(lfe is not None), 1)
    put(16, 5)
    put(31, 5)                  # dialnorm
    put(0, 1)
    if acmod == 0:
        put(31, 5)
        put(0, 1)
    put(0, 1+1)                 # mixmdate, infomdate
    put(0, 1)                   # convsync
    put(0, 1)                   # addbsie
    # E.1.2.3
    put(2, 2)                   # snroffststr: an offset for every channel
    put(0, 1)                   # transproce
    put(0b1111111, 7)           # blkswe, dithflage, bamode, frmfgaincode, dbaflde, skipflde,
    if acmod > 1:               # spxattene
        put(int(joint is not None), 1)
        put(0, blocks-1)        # cplstre
    for again in range(blocks):
        if joint:
            put(0 if again else joint["strategy"], 2)
        for c in channels:
            put(0 if again else c["strategy"], 2)
    if lfe is not None:
        put(1, 1)
        put(0, blocks-1)
    put(0, 1)                   # convexpstre
    for c in channels:
        att = c.get("spxattencod")
        put(int(att is not None), 1)
        if att is not None:
            put(att, 5)
    put(0, blocks-1)            # blkstrtinfoe

    # E.1.2.4
    def opening():
        for c in channels:
            put(c.get("blksw", 0), 1)
        for c in channels:
            put(c.get("dithflag", 0), 1)
        put(0, 1)               # dynrnge
        if acmod == 0:
            put(0, 1)

    def gains():
        put(1, 1)               # fgaincode: without it the codes fall back to 4
        for c in every:
            put(c.get("fgain", 0), 3)
        put(0, 1)               # convsnroffste

    def closing(words):
        put(0, 1)               # skiple
        starts.append(sum(map(len, bits)))
        bits.append(words)

    every = ([joint] if joint else [])+list(channels)+([lfe] if lfe is not None else [])
    opening()
    put(int(spx is not None), 1)
    if spx:
        if acmod != 1:
            for c in channels:
                put(int("spxco" in c), 1)
        put(spx["spxstrtf"], 2)
        put(spx["spxbegf"], 3)
        put(spx["spxendf"], 3)
        joins(put, spx["spxbndstrc"])
        for c in channels:
            if "spxco" in c:
                blend, master, exps, mants = c["spxco"]
                put(blend, 5)
                put(master, 2)
                for e, m in zip(exps, mants, strict=True):
                    put(e, 4)
                    put(m, 2)
    if joint:
        put(int(ecpl is not None), 1)
        if acmod != 2:
            for c in channels:
                put(int(coupled(c)), 1)
    if cpl:
        phase = cpl.get("phsflg")
        if acmod == 2:
            put(int(phase is not None), 1)
        put(cpl["cplbegf"], 4)
        if not spx:
            put(cpl["cplendf"], 4)
        joins(put, cpl["cplbndstrc"])
        for c in channels:
            if "cplco" in c:
                master, exps, mants = c["cplco"]
                put(master, 2)
                for e, m in zip(exps, mants, strict=True):
                    put(e, 4)
                    put(m, 4)
        if acmod == 2 and phase is not None:
            for f in phase:
                put(f, 1)
    if ecpl:
        put(ecpl["ecplbegf"], 4)
        if not spx:
            put(ecpl["ecplendf"], 4)
        joins(put, ecpl["ecplbndstrc"])
        put(0, 1)               # ecplangleintrp
        first = True
        for c in channels:
            if "ecplamp" in c:
                for a in c["ecplamp"]:
                    put(a, 5)
                if not first:
                    for _ in c["ecplamp"]:
                        put(0, 6+3)
                    put(0, 1)
                first = False
    for f in remat:
        put(f, 1)
    for c in channels:
        if not coupled(c) and "spxco" not in c:
            put(c["chbwcod"], 6)
    if joint:
        exponents(put, joint)
    for c in channels:
        exponents(put, c)
        put(0, 2)               # gainrng
    if lfe is not None:
        exponents(put, lfe)
    put(1, 1)                   # baie
    for value, width in zip(ba, (2, 2, 2, 2, 3), strict=True):
        put(value, width)
    put(csnr, 6)
    for c in every:
        put(c.get("fsnr", 0), 4)
    gains()
    if joint:
        put(joint["cplfleak"], 3)
        put(joint["cplsleak"], 3)
    segments = [c.get("dba") for c in every if c is not lfe]
    put(int(any(segments)), 1)
    if any(segments):
        for d in segments:
            put(1 if d else 2, 2)
        for d in filter(None, segments):
            put(len(d[0])-1, 3)
            for offset, length, value in zip(*d, strict=True):
                put(offset, 5)
                put(length, 4)
                put(value, 3)
    closing(mantissas[0])
    if blocks == 2:
        opening()
        put(0, 1)               # spxstre
        for c in channels:
            if spx and "spxco" in c:
                put(0, 1)       # spxcoe
        if ecpl:
            put(0, 1)           # ecplangleintrp
        first = True
        for c in channels:
            if cpl and "cplco" in c:
                put(0, 1)       # cplcoe
            if ecpl and "ecplamp" in c:
                put(0, 1 if first else 1+1+1)   # ecplparam1e, ecplparam2e, ecpltrans
                first = False
        if acmod == 2:
            put(0, 1)           # rematstr
        put(0, 1+1)             # baie, snroffste
        gains()
        if joint:
            put(0, 1)           # cplleake
        put(0, 1)               # deltbaie
        closing(mantissas[1])
    text = "".join(bits)
    assert len(text)+18 <= size*8, len(text)
    return int(text.ljust(size*8, "0"), 2).to_bytes(size, "big"), starts


def coupled(c):
    return "cplco" in c or "ecplamp" in c


def joins(put, structure):
    """The band structure, or the word that it is the default."""
    put(int(structure is not None), 1)
    for j in structure or ():
        put(j, 1)


def exponents(put, c):
    put(c["absexp"], 4)
    for g in c["gexp"]:
        put(g, 7)

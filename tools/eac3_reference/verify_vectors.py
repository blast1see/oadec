"""Replay frozen JSONL and check code, field, table and alternative coverage."""
from collections import Counter, defaultdict
import json
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
import reference as r
import tables as t
from make_vectors import encode


class Addresses:
    def __init__(self, values):
        self.values = values
        self.used = set()

    def __getitem__(self, i):
        self.used.add(i)
        return self.values[i]


def result(fn, args, option=None):
    try:
        value = fn(**args, **({option: True} if option else {}))
    except ValueError as err:
        if not option:
            raise
        return {"error":str(err)}
    return json.loads(json.dumps(value, default=encode, allow_nan=False))


def verify():
    options = {
        "exponents":["printed_m2"],
        "bit_allocation":["additive_snr","relative_delta","byte_storage",
                          "unconditional_lowcomp","zero_next"],
        "mantissas":["reject_group"],
        "rematrix":[],
        "inverse_transform":["literal_n","short_alias","fractional_limit"],
        "coupling":["phase_per_subband","absolute_default"],
        "spectral_extension":["literal_notch","internal_notches"],
    }
    usage = Counter()
    fields = defaultdict(set)
    codes = defaultdict(set)
    seen = set()
    words = [0,5,7,3,7,4,5,6,7,8,9,10,11,12,14,16]
    for stage, keys in options.items():
        count = 0
        for line in (Path("vectors")/(stage+".jsonl")).read_text().splitlines():
            row = json.loads(line)
            args = row["in"]
            label = stage,row["name"]
            assert row["stage"] == stage and row["clause"] and label not in seen, label
            seen.add(label)
            count += 1
            fn = getattr(r,stage)
            if stage == "exponents" and "code" in args:
                fn = r.frame_strategy
            if stage == "mantissas":
                args["data"] = bytes.fromhex(args["data"])
            expected = row["out"]
            assert result(fn,args) == expected, label
            alt = row.get("out_alt",{})
            assert set(alt) <= set(keys), label
            for key in keys if fn != r.frame_strategy else ():
                other = result(fn,args,key)
                assert other == alt.get(key,expected), (label,key)
                assert (other != expected) == (key in alt), (label,key)
                usage[key] += int(key in alt)
            if stage == "mantissas":
                for block,decoded in zip(args["blocks"],expected["blocks"],strict=True):
                    for ch,out in zip(block,decoded["channels"],strict=True):
                        for b,v in zip(ch["bap"],out["bins"],strict=True):
                            if b:
                                codes[b].add(v["word"])
                                threshold = {1:27,2:125,3:7,4:121,5:15}.get(b,1 << words[b])
                                assert v["word_defined"] == (v["word"] < threshold)
                                if not v["word_defined"] and v["code"] >= t.LEVELS[b]:
                                    assert v["mantissa"] is v["coefficient"] is None
            for obj in [args]+(args["channels"] if stage=="coupling" else []):
                for k,v in obj.items():
                    if type(v)==int:
                        fields[k].add(v)
                    elif isinstance(v,list) and all(type(x)==int for x in v):
                        fields[k].update(v)
        print(stage,count)
    for b in range(1,16):
        assert codes[b] == set(range(1 << words[b])), b
    for key,n in dict(code=32, strategy=4, absexp=16, gexp=125, exp=25, fscod=3,
                      sdcycod=4, fdcycod=4, sgaincod=4, dbpbcod=4, floorcod=8,
                      csnroffst=64, fsnroffst=16, fgaincod=8, cplfleak=8, cplsleak=8,
                      deltbae=3, deltnseg=8, deltoffst=32, deltlen=16, deltba=8,
                      start_bit=8, rematstr=2, rematflg=2, cplbegf=16, ecplbegf=16,
                      blksw=2, mstrcplco=4, cplcoexp=16, cplcomant=16, phsflg=2,
                      spxstrtf=4, spxbegf=8, spxendf=8, spxblnd=32, spxattencod=32,
                      mstrspxco=4, spxcoexp=16, spxcomant=4).items():
        assert fields[key] == set(range(n)), (key,fields[key])
    assert fields["cplendf"] == set(range(-2,16))
    assert all(usage[k] for keys in options.values() for k in keys), usage
    print(len(seen), "records,",sum(usage.values()), "alternative results")


if __name__ == "__main__":
    t.LATAB = Addresses(t.LATAB)
    t.BAPTAB = Addresses(t.BAPTAB)
    verify()
    assert {k//10 for k in t.LATAB.used} == set(range(26))
    assert t.BAPTAB.used == set(range(64))


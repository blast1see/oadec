"""Check the numerical tables against the supplied A/52 PDF. No decoder input."""
import re
import subprocess
import sys
from fractions import Fraction as F
from itertools import zip_longest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
import reference as r
import tables as t


def pages():
    data = subprocess.check_output(["pdftotext", "-layout", "-enc", "UTF-8", "A52-2018.pdf", "-"])
    return [""] + [s.replace("\u2013","-").replace("\u2018","'").replace("\u2019","'")
                   for s in data.decode("utf8").split("\f")]


def rows(page, pattern):
    return [line.split() for line in page.splitlines() if re.fullmatch(pattern, line.strip())]


def halves(page, width):
    values = rows(page, r"(?:\d+|0x[\da-f]+)(?:\s+(?:\d+|0x[\da-f]+)){"+str(width*2-1)+"}")
    merged = [row[j:j+width] for j in (0,width) for row in values]
    return [tuple(int(s,0) for s in row) for row in merged]


def matrix(page, convert):
    data = []
    for i, line in enumerate(rows(page, r"A=\d+\s+.*")):
        assert int(line[0][2:]) == i
        data.extend(convert(x) for x in line[1:])
    return data


def comparisons(p):
    for i, size in enumerate((1,2,4),1):
        actual = rows(p[59 if i==1 else 60], r"[+-]?\d"+r"\s+\d"*size)
        yield f"6.{i}", [(x-2,)+(0,)*(size-1)+(x,) for x in range(4,-1,-1)], [
            tuple(map(int,row)) for row in actual]
    for n, limit in ((60,4),(61,2)):
        actual = rows(p[n], r"'[01]+'\s+(?:reuse prior exponents|D\d+)\s+\d+")
        yield f"6.{n-56}", list(enumerate((0,3,6,12)[:limit])), [
            (int(a[0].strip("'"),2),int(a[-1])) for a in actual]
    cells = re.findall(r"(?m)^\s*(\d+)\s+0x([0-9a-f]+)\s*$",p[71]+p[72])
    for i, table in enumerate((t.SLOWDEC,t.FASTDEC,t.SLOWGAIN,t.DBPB,t.FLOOR,t.FASTGAIN),6):
        yield f"6.{i}", list(enumerate(table)), [(int(k),int(v,16)) for k,v in cells[:len(table)]]
        cells = cells[len(table):]
    assert not cells
    yield "6.12", list(zip(range(50),t.BNDTAB,t.BNDSZ)), halves(p[72],3)
    yield "6.13", t.MASKTAB, matrix(p[73],int)
    yield "6.14", t.LATAB, matrix(p[74],lambda x:int(x,16))
    yield "6.15", [(i,*row) for i,row in enumerate(t.HTH)], halves(p[75],4)
    yield "6.16", list(enumerate(t.BAPTAB)), halves(p[76],2)
    for n in (77,78):
        actual = []
        for line in rows(p[n],r"\d+\s+[\d,]+\s+.*"):
            digit,levels = map(int,[line[0],line[1].replace(",","")])
            bits = line[-1].strip("()").split("/")
            actual.append((digit,levels,int(bits[0]),int(bits[1]) if len(bits)>1 else 1))
        yield f"6.{n-60}",list(zip(range(16),t.LEVELS,t.BITS,t.COUNT)),actual
    codes = rows(p[79]+p[80],r"\d+\s+(?:-?\d+\./\d+|0)")
    for b in range(1,6):
        n = t.LEVELS[b]
        yield f"6.{18+b}",[(i,r.quantized(b,i)) for i in range(n)], [
            (int(k),F(v.replace("./","/"))) for k,v in codes[:n]]
        codes = codes[n:]
    assert not codes
    bands = rows(p[85],r"\d\s+\d+\s+(?:\d+|A)\s+.*")
    for j, begin in enumerate((None,3,1,0)):
        args = {} if begin is None else dict(cplinu=1,cplbegf=begin)
        n = (4,4,3,2)[j]
        result = r.rematrix([0]*253,[0]*253,252,252,1,[0]*n,**args)
        actual = [(int(i),int(a),36+12*begin if b=="A" else int(b)) for i,a,b,*_ in bands[:n]]
        yield f"6.{25+j} bins",[(i,*v) for i,v in enumerate(result["bands"])],actual
        bands = bands[n:]
    yield "6.33", t.WINDOW, matrix(p[103],lambda x:int(x.replace(".","")))
    frame = rows(p[174],r"\d+(?:\s+(?:D\d+|R)){6}")
    labels = ["R","D15","D25","D45"]
    yield "E.1.9",[(i,*r.frame_strategy(i)) for i in range(32)], [
        (int(row[0]),*map(labels.index,row[1:])) for row in frame]
    starts = {r.ecpl_start(code):code for code in range(16)}
    ecpl = []
    for i,x in enumerate(t.ECPL):
        row = [i,x]
        if i < 22:
            row.append(t.ECPL[i+1]-1)
        if x in starts:
            row.append(starts[x])
        if i >= 7:
            row.append(i-7)
        ecpl.append(tuple(row))
    yield "E.2.8",ecpl,[tuple(map(int,row)) for row in rows(p[205],r"\d+(?:\s+\d+){2,4}")]
    yield "E.2.9",list(enumerate(t.ECPL[:-1])),[
        tuple(map(int,row)) for row in rows(p[206],r"\d+\s+\d+")]
    yield "4.10 counts",[4,4,3,2],[int(l.split()[-1]) for l in p[47].splitlines()
                                    if "cplinu" in l and l.strip()[-1:].isdigit()]
    yield "4.11",list(enumerate(["reuse","new","perform","reserved"])),[
        (int(row[0].strip("'"),2),row[1]) for row in rows(p[49],r"'[01]{2}'\s+.*")]
    yield "4.12",[(i,r.delta_bands(1,0,[0],[1],[i],"fbw")[0][1]*6//128) for i in range(8)],[
        (int(k.strip("'"),2),int(v)) for k,v,_ in rows(p[50],r"'[01]{3}'\s+[+-]\d+\s+dB")]


    for page,name in ((46,"4.9"),(179,"E.1.11")):
        yield name,[(i,1 << (3*i)) for i in range(4)],[
            (int(k.strip("'"),2),1 if v=="1" else 1 << int(v[2:]))
            for k,v in rows(p[page],r"'[01]{2}'\s+(?:1|2-\d+)")]
    yield "6.24 bins",[(i,37+12*i,48+12*i) for i in range(18)],[
        tuple(map(int,row[:3])) for row in rows(p[82],r"\d+\s+\d+\s+\d+\s+\d+\..*")]
    for page,name,data,base in ((178,"E.1.10",t.SPX_DEFAULT,0),(180,"E.1.12",t.CPL_DEFAULT,1)):
        yield name,list(enumerate(data[base:],base)),[
            tuple(map(int,row)) for row in rows(p[page],r"\d+\s+[01]")]
    spx = []
    for i in range(18):
        first = 25+12*i
        row = [i,first]
        if i < 17:
            row.append(first+11)
        for fn in (r.spx_begin,r.spx_end):
            row.extend(k for k in range(8) if fn(k)==first)
        spx.append(tuple(row))
    yield "E.2.11",spx,[tuple(map(int,row)) for row in rows(p[217],r"\d+(?:\s+\d+){2,4}")]
    yield "E.2.12",[(i,*row) for i,row in enumerate(t.ATTEN)],[
        (int(i),*map(float,row)) for i,*row in rows(p[223],r"\d+(?:\s+0\.\d+){3}")]


def main():
    report = ["# Numerical comparison with A/52:2018", "",
              "Table identifiers below follow TS 102 366 V1.4.1. Indexing starts at zero.",
              "Each record is one row or one linear address. All fields of a tuple are compared.",
              "Only numerical inputs to the stages are used, including exact group ratios and bin limits.",
              "Frequency annotations and rounded average bit costs are excluded.", "",
              "| ETSI table | ETSI records | A/52 records | Differences |", "|---|---:|---:|---:|"]
    differences = []
    for name, left, right in comparisons(pages()):
        assert left and right, name
        count = 0
        for i, (a,b) in enumerate(zip_longest(left,right,fillvalue="absent")):
            if a != b:
                differences.append(f"- {name} at {i} has ETSI {a} and A/52 {b}.")
                count += 1
        report.append(f"| {name} | {len(left)} | {len(right)} | {count} |")
    report += ["", "## Differences", ""] + (differences or ["None."])
    report += ["", "Table 6.14 is addressed only through 255. Table E.2.8 supplies the terminal",
               "boundary 253 missing from E.2.9. Neither length difference changes a lookup.", ""]
    Path("TABLES.md").write_text("\n".join(report),encoding="utf8",newline="\n")
    print("\n".join(differences) or "No differences")


if __name__ == "__main__":
    main()

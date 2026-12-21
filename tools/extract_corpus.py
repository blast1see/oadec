r"""Extract raw TrueHD / E-AC-3 / AC-3 elementary streams from the test MKVs.

Reads each MKV once (mkvextract can pull several tracks in one pass) and writes a
manifest with sizes.  Real media never enters the repository; this only fills the
work directory named by OADEC_MEDIA (default work).

The clips the tests and gates read are heads of these tracks; a JOC head is the
track's first 3,000,000 bytes. Every clip's recipe, size and SHA-256 is in
docs/audit/evidence/verification-upgrade-2026-11/ (11 and 12).
"""
from __future__ import annotations

import glob
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

MKVMERGE = r"mkvmerge.exe"
MKVEXTRACT = r"mkvextract.exe"
WORK = Path(os.environ.get("OADEC_MEDIA", r"work"))

# The sources are named in a JSON file outside the repository (OADEC_CORPUS_SOURCES):
# {"tracks": [[mkv path, [[codec_id, language or null, destination relative to WORK, channels?], ...]], ...],
#  "copies": [[file or glob, destination relative to WORK], ...]}
def sources() -> tuple[list, list]:
    path = os.environ.get("OADEC_CORPUS_SOURCES")
    if not path:
        sys.exit("OADEC_CORPUS_SOURCES names no list of sources")
    listed = json.loads(Path(path).read_text(encoding="utf-8"))
    copies = [(found, dst) for src, dst in listed.get("copies", [])
              for found in (sorted(glob.glob(os.path.expandvars(src)))[:1] or [src])]
    return listed.get("tracks", []), copies


def identify(mkv: str) -> list[dict]:
    out = subprocess.run([MKVMERGE, "-J", mkv], capture_output=True, text=True, encoding="utf-8", errors="replace")
    if out.returncode != 0:
        raise RuntimeError(f"mkvmerge -J failed for {mkv}: {out.stderr[:400]}")
    return json.loads(out.stdout)["tracks"]


def pick(tracks: list[dict], codec_id: str, lang: str | None, channels: int | None = None) -> dict | None:
    cands = [t for t in tracks if t["type"] == "audio" and t["properties"].get("codec_id") == codec_id]
    if channels:
        cands = [t for t in cands if t["properties"].get("audio_channels") == channels]
    if lang:
        pref = [t for t in cands if t["properties"].get("language") == lang]
        cands = pref or cands
    return cands[0] if cands else None


def main() -> int:
    manifest_path = WORK / "ref" / "corpus.json"
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest: dict = {"created": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "streams": {}}
    only = set(sys.argv[1:])
    jobs, copies = sources()

    for mkv, wanted in jobs:
        if only and not any(Path(w[2]).stem in only for w in wanted):
            continue
        if not Path(mkv).exists():
            print(f"MISSING  {mkv}", flush=True)
            continue
        tracks = identify(mkv)
        args = []
        for codec_id, lang, dst, *channels in wanted:
            dst_path = WORK / dst
            if dst_path.exists() and dst_path.stat().st_size > 0:
                print(f"SKIP     {dst} (exists)", flush=True)
                continue
            t = pick(tracks, codec_id, lang, *channels)
            if t is None:
                print(f"NOTRACK  {codec_id}/{lang} in {Path(mkv).name}", flush=True)
                continue
            args.append((t["id"], dst_path, t))
        if not args:
            continue
        cmd = [MKVEXTRACT, "tracks", mkv] + [f"{tid}:{p}" for tid, p, _ in args]
        t0 = time.time()
        print(f"EXTRACT  {Path(mkv).name} -> {[str(p.name) for _, p, _ in args]}", flush=True)
        res = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
        dt = time.time() - t0
        if res.returncode != 0:
            print(f"FAILED   {res.stderr[:400]}", flush=True)
            continue
        for tid, p, t in args:
            manifest["streams"][p.name] = {
                "source": mkv, "track_id": tid, "codec_id": t["properties"].get("codec_id"),
                "language": t["properties"].get("language"), "track_name": t["properties"].get("track_name"),
                "bytes": p.stat().st_size, "seconds": round(dt, 1),
            }
            print(f"DONE     {p.name}  {p.stat().st_size/1e9:.3f} GB  ({dt:.0f} s)", flush=True)

    for src, dst in copies:
        dst_path = WORK / dst
        if dst_path.exists() and dst_path.stat().st_size > 0:
            print(f"SKIP     {dst} (exists)", flush=True)
            continue
        if not Path(src).exists():
            print(f"MISSING  {src}", flush=True)
            continue
        t0 = time.time()
        shutil.copyfile(src, dst_path)
        manifest["streams"][dst_path.name] = {"source": src, "bytes": dst_path.stat().st_size, "seconds": round(time.time() - t0, 1)}
        print(f"COPIED   {dst}  {dst_path.stat().st_size/1e9:.3f} GB", flush=True)

    manifest_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    print(f"MANIFEST {manifest_path}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())

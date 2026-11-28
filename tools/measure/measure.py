"""Version-locked measurement runner for oadec's Dolby comparisons (round 6, P4).

    python tools/measure/measure.py lock-init --template tools/measure/oracles.lock.example.json \\
           --root dme_dee=... --root drp=... --out <local>/oracles.local.json
    python tools/measure/measure.py lock-verify --lock <local>/oracles.local.json
    python tools/measure/measure.py capture --lock L --exe dee_dthd_encoder --out-dir D -- --help
    python tools/measure/measure.py manifest --lock L --records D --spec S --out M.json
    python tools/measure/measure.py validate M.json
    python tools/measure/measure.py selftest

The runner imports nothing from oadec: oadec is one more locked binary. Every
command that runs a tool verifies that tool's lock first and stops with exit 3
when it does not hold. Stop 1 of round 6 allows identity calls only
(`--help`, `--version`, `--morehelp <topic>`, `gst-inspect-1.0 <element>`);
`capture` refuses anything else. Encoding and decoding scenarios are stop 2.

`run` (stop 2) starts one call of a measurement of scenarios.json: only the
executables its call recipes name (plus oadec, truehdd, FFmpeg, Python), never
an authorisation-file argument, gst-launch pipelines only from a fixed list of
elements; the tool's lock is verified on every call.

Exit codes: 0 done, 1 the tool itself failed (`run`), 2 usage or refused call,
3 lock does not hold, 4 manifest refused (schema violation or path/licensing
leak), 5 tool timed out.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import lock as locklib  # noqa: E402
import minischema  # noqa: E402
import scrub  # noqa: E402

REPO = HERE.parent.parent
SCHEMA = REPO / "docs" / "schemas" / "measurement-manifest.schema.json"
EXIT_USAGE, EXIT_LOCK, EXIT_MANIFEST, EXIT_TIMEOUT = 2, 3, 4, 5
TIMEOUT_S = 60

# Stop 1 allows these calls and no others.
_IDENTITY_ARGS = [
    re.compile(r"^--help$"),
    re.compile(r"^--version$"),
    re.compile(r"^-version$"),  # FFmpeg's spelling
    re.compile(r"^--version 1$"),  # atmos_info takes a value
    re.compile(r"^--morehelp [a-z0-9_-]+$"),
]
_GST_ELEMENT = re.compile(r"^dlb[a-z0-9]+$")


def identity_call_allowed(eid: str, args: list[str]) -> bool:
    joined = " ".join(args)
    if eid == "gst_inspect":
        return args == ["--version"] or (len(args) == 1 and bool(_GST_ELEMENT.match(args[0])))
    return any(p.match(joined) for p in _IDENTITY_ARGS)


def slug(eid: str, args: list[str]) -> str:
    tail = "_".join(re.sub(r"[^A-Za-z0-9]+", "", a) for a in args) or "noargs"
    return f"{eid}__{tail}"


def _kill_tree(pid: int) -> None:
    if os.name == "nt":
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(pid)], capture_output=True)
    else:
        try:
            os.kill(pid, 9)
        except OSError:
            pass


def run_tool(exe: Path, args: list[str], env: dict, timeout: int,
             cwd: Path | None = None) -> tuple[int | None, bytes, bool, float]:
    """Run a tool with stdin closed and stdout+stderr captured; on timeout kill
    the whole process tree. Returns (exit code or None, output, timed out, seconds)."""
    t0 = time.monotonic()
    proc = subprocess.Popen([str(exe), *args], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, env=env, cwd=str(cwd or exe.parent))
    try:
        out, _ = proc.communicate(timeout=timeout)
        return proc.returncode, out, False, time.monotonic() - t0
    except subprocess.TimeoutExpired:
        _kill_tree(proc.pid)
        out, _ = proc.communicate()
        return None, out, True, time.monotonic() - t0


def _env_for(eid: str, lk: dict, out_dir: Path) -> dict:
    env = dict(os.environ)
    if eid in ("gst_inspect", "gst_launch"):
        drp = next(t for t in lk["tools"].values() if t["token"] == "DRP")["root"]
        env["GST_PLUGIN_PATH"] = str(Path(drp) / "gst-plugins")
        env["PATH"] = drp + os.pathsep + env.get("PATH", "")
        # a registry of our own, so another GStreamer on the machine is not consulted
        env["GST_REGISTRY"] = str(out_dir / "gst-registry.bin")
    return env


def cmd_lock_init(a) -> int:
    template = json.loads(Path(a.template).read_text(encoding="utf-8"))
    roots = dict(r.split("=", 1) for r in a.root)
    lk = locklib.init_lock(template, roots)
    locklib.write(lk, Path(a.out))
    n = sum(len(t["files"]) for t in lk["tools"].values())
    print(f"lock written: {len(lk['tools'])} tools, {n} files")
    return 0


def cmd_lock_verify(a) -> int:
    try:
        lk = locklib.load(Path(a.lock))
        locklib.verify(lk, a.tool or None)
    except locklib.LockError as e:
        print("LOCK DOES NOT HOLD:", file=sys.stderr)
        for p in e.problems:
            print("  " + p, file=sys.stderr)
        return EXIT_LOCK
    print("lock holds")
    return 0


def cmd_capture(a) -> int:
    args = list(a.args)
    if args and args[0] == "--":
        args = args[1:]
    if not identity_call_allowed(a.exe, args):
        print(f"refused: stop 1 allows identity calls only, not {a.exe} {' '.join(args)}", file=sys.stderr)
        return EXIT_USAGE
    try:
        lk = locklib.load(Path(a.lock))
        ex = lk["executables"].get(a.exe)
        if ex is None:
            raise locklib.LockError([f"executable {a.exe} is not in the lock"])
        locklib.verify(lk, [ex["tool"]])
    except locklib.LockError as e:
        print("LOCK DOES NOT HOLD:", *e.problems, sep="\n  ", file=sys.stderr)
        return EXIT_LOCK
    exe, frec, tool = locklib.executable(lk, a.exe)
    out_dir = Path(a.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    code, out, timed_out, secs = run_tool(exe, args, _env_for(a.exe, lk, out_dir), a.timeout)
    s = slug(a.exe, args)
    (out_dir / f"{s}.txt").write_bytes(out)
    record = {
        "executable": a.exe,
        "file": ex["file"],
        "tool": ex["tool"],
        "exe_sha256": frec["sha256"],
        "args": args,
        "exit_code": code,
        "timed_out": timed_out,
        "seconds": round(secs, 3),
        "output_sha256": hashlib.sha256(out).hexdigest(),
        "output_bytes": len(out),
        "captured_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    (out_dir / f"{s}.json").write_text(json.dumps(record, indent=1) + "\n", encoding="utf-8")
    print(f"{s}: exit {code}, {len(out)} bytes, {secs:.1f}s" + (" TIMED OUT (process tree killed)" if timed_out else ""))
    return EXIT_TIMEOUT if timed_out else 0


SCENARIOS = HERE / "scenarios.json"
# Tools that are not Dolby's and may run in any scenario (oadec under test, the
# second opinion, the analysis interpreter, FFmpeg for containers).
_ANY_SCENARIO = {"oadec_path", "oadec_b0", "truehdd", "ffmpeg", "python_numpy"}
# The trial encodes of stop 2 (S1) are not a measurement of scenarios.json.
_S1_EXES = {"dee_ddpjoc_encoder", "dee_dthd_encoder", "dee_ddp_encoder"}
# gst-launch elements a measurement may build a pipeline from.
_GST_OK = re.compile(r"^(dlb[a-z0-9]+|filesrc|filesink|identity|qtdemux|capssetter|audioconvert|wavenc|"
                     r"fakesink|queue)$")
_REFUSED_ARGS = re.compile(r"^(-l|--licen[cs]e(-file)?)$")


def _scenario_index() -> dict[str, dict]:
    plan = json.loads(SCENARIOS.read_text(encoding="utf-8"))
    return {m["id"]: m for sc in plan["scenarios"] for m in sc["measurements"]}


def scenario_exes(lk: dict, sid: str, index: dict | None = None) -> set[str]:
    """Executables a measurement may start: the ones its call recipes name
    (`<TOKEN>/file.exe`, following 'as M1.1'), plus the non-Dolby tools."""
    if sid == "S1":
        return set(_S1_EXES) | _ANY_SCENARIO
    index = index if index is not None else _scenario_index()
    if sid not in index:
        raise ValueError(f"unknown scenario {sid}")
    by_file = {(lk["tools"][e["tool"]]["token"], e["file"].lower()): eid for eid, e in lk["executables"].items()}
    allowed, todo, seen = set(_ANY_SCENARIO), [sid], set()
    while todo:
        cur = todo.pop()
        if cur in seen:
            continue
        seen.add(cur)
        for call in index[cur].get("dolby_calls", []):
            for ref in re.findall(r"\bas (M\d\.\d+)", call):
                todo.append(ref)
            for tok, name in re.findall(r"<([A-Z0-9_]+)>/([A-Za-z0-9_.-]+\.exe)", call):
                eid = by_file.get((tok, name.lower()))
                if eid:
                    allowed.add(eid)
    return allowed


def run_call_allowed(lk: dict, sid: str, eid: str, args: list[str], index: dict | None = None) -> str | None:
    """None when the call may run, otherwise why not."""
    if eid not in scenario_exes(lk, sid, index):
        return f"{eid} is not named by the call recipes of {sid}"
    bad = [a for a in args if _REFUSED_ARGS.match(a)]
    if bad:
        return f"argument {bad[0]} is not passed to any tool"
    if eid == "gst_launch":
        elements = [args[0]] + [args[i + 1] for i, a in enumerate(args[:-1]) if a == "!"] if args else []
        for el in elements:
            if not el.startswith(("audio/", '"audio/')) and not _GST_OK.match(el):
                return f"gst element {el} is not on the list"
    return None


def cmd_run(a) -> int:
    """One call of a stop-2 measurement: lock verified for that tool, call
    checked against the scenario, full command logged locally, tokenised
    command recorded for the manifest."""
    args = list(a.args)
    if args and args[0] == "--":
        args = args[1:]
    try:
        lk = locklib.load(Path(a.lock))
        ex = lk["executables"].get(a.exe)
        if ex is None:
            raise locklib.LockError([f"executable {a.exe} is not in the lock"])
        locklib.verify(lk, [ex["tool"]])
    except locklib.LockError as e:
        print("LOCK DOES NOT HOLD:", *e.problems, sep="\n  ", file=sys.stderr)
        return EXIT_LOCK
    why = run_call_allowed(lk, a.scenario, a.exe, args)
    if why:
        print(f"refused: {why}", file=sys.stderr)
        return EXIT_USAGE
    exe, frec, _ = locklib.executable(lk, a.exe)
    out_dir = Path(a.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    code, out, timed_out, secs = run_tool(exe, args, _env_for(a.exe, lk, out_dir), a.timeout, cwd=out_dir)
    roots = locklib.roots_by_token(lk)
    if a.work:
        roots["WORK"] = a.work
    tag = a.tag or slug(a.exe, args)[:80]
    (out_dir / f"{tag}.out.txt").write_bytes(out)
    record = {
        "scenario": a.scenario, "tag": tag, "executable": a.exe, "exe_sha256": frec["sha256"],
        "exit_code": code, "timed_out": timed_out, "seconds": round(secs, 3),
        "output_sha256": hashlib.sha256(out).hexdigest(),
        "command_tokenised": scrub.scrub_text(" ".join([f"<{lk['tools'][ex['tool']]['token']}>/{ex['file']}", *args]),
                                              roots),
        "utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    (out_dir / f"{tag}.run.json").write_text(json.dumps(record, indent=1) + "\n", encoding="utf-8")
    with open(out_dir / "run-log.local.jsonl", "a", encoding="utf-8") as log:
        log.write(json.dumps({**record, "command": [str(exe), *args]}) + "\n")
    print(f"{a.scenario} {tag}: exit {code}, {secs:.1f}s" + (" TIMED OUT (process tree killed)" if timed_out else ""))
    return EXIT_TIMEOUT if timed_out else (0 if code == 0 else 1)


_VERSION_RE = [
    re.compile(r"Version\s*[:=]?\s*v?(\d+(?:\.\d+)+[^\s,]*)", re.I),
    re.compile(r"\bv(\d+\.\d+(?:\.\d+)*)\b"),
    re.compile(r"version\s+(\d+(?:\.\d+)+)", re.I),
]


def version_from_output(text: str) -> str | None:
    """The first line that states a version, cut to that line (scrubbed later)."""
    for line in text.splitlines():
        for pat in _VERSION_RE:
            if pat.search(line):
                return line.strip()[:200]
    return None


def identity_versions(identity: dict | None) -> dict[str, dict]:
    """Version strings of an M0 identity manifest, by executable name: what a
    measurement manifest may name a tool's version by, when the SHA-256 is the same."""
    if not identity:
        return {}
    return {t["name"]: t for t in identity.get("tool_versions", []) if t.get("version_string")}


def build_manifest(lk: dict, records_dir: Path | None, spec: dict, identity: dict | None = None,
                   identity_name: str = "m0-tool-identity.json") -> dict:
    """A repository manifest from the local lock, the capture records, an M0
    identity manifest and a hand-written spec (scenario, measurements, inputs).
    A tool's version comes from its own capture records, else from the identity
    manifest when that names the same SHA-256. Paths are scrubbed here."""
    known = identity_versions(identity)
    roots = locklib.roots_by_token(lk)
    for tok, path in spec.get("extra_roots", {}).items():
        roots[tok] = path
    versions: dict[str, dict] = {}
    if records_dir:
        for rec_path in sorted(records_dir.glob("*.json")):
            rec = json.loads(rec_path.read_text(encoding="utf-8"))
            if "executable" not in rec:
                continue
            text = (records_dir / (rec_path.stem + ".txt")).read_bytes().decode("utf-8", "replace")
            v = versions.setdefault(rec["executable"], {"version_string": None, "from": None})
            found = version_from_output(text)
            if found and (v["version_string"] is None or rec["args"] == ["--version"]):
                v["version_string"], v["from"] = found, " ".join(rec["args"])
    tool_versions = []
    for eid, ex in sorted(lk["executables"].items()):
        tool = lk["tools"][ex["tool"]]
        frec = tool["files"][ex["file"]]
        override = spec.get("versions", {}).get(eid)
        found = versions.get(eid, {})
        vs = override["version_string"] if override else found.get("version_string")
        src = override["source"] if override else (f"output of {found['from']}" if found.get("from") else None)
        why = None
        if not vs and eid in known:
            if known[eid]["sha256"] == frec["sha256"]:
                vs = known[eid]["version_string"]
                src = f"{identity_name} (same SHA-256): {known[eid]['version_source']}"
            else:
                why = f"its SHA-256 differs from the one {identity_name} names, so that record's version is not used"
        if not vs and why is None:
            if eid in versions:
                why = "the tool printed no version string in the captured output"
            elif identity is None:
                why = "no capture record and no identity manifest were given to the manifest builder"
            else:
                why = f"{identity_name} names no version for it"
        entry = {
            "name": eid,
            "file": scrub.basename_only(ex["file"]),
            "product": tool["label"],
            "product_version": tool["product_version"],
            "version_string": scrub.scrub_text(vs, roots) if vs else None,
            "version_source": src or "not obtained",
            "sha256": frec["sha256"],
            "bytes": frec["bytes"],
            "tool_files_sha256": locklib.files_digest(tool["files"]),
            "tool_file_count": len(tool["files"]),
        }
        if not vs:
            entry["version_unavailable_reason"] = (override or {}).get("reason") or spec.get(
                "version_missing_reason", {}).get(eid, why)
        tool_versions.append(entry)

    def io_list(items):
        out = []
        for it in items:
            p = Path(it["path"])
            rec = {"label": it["label"]}
            if p.is_file():
                rec["sha256"] = locklib.sha256_file(p)
                rec["bytes"] = p.stat().st_size
            else:
                rec["sha256"] = None
                rec["missing_reason"] = it.get("missing_reason", "file not present")
            out.append(rec)
        return out

    measurements = scrub.scrub_value(spec.get("measurements", []), roots)
    manifest = {
        "schema": "oadec-measurement-manifest",
        "schema_version": 1,
        "round": spec.get("round", "6"),
        "scenario": spec["scenario"],
        "title": spec["title"],
        "created_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "lock": {
            "lock_format": lk["lock_format"],
            "lock_created_utc": lk["created_utc"],
            "tools": {tid: {"label": t["label"], "product_version": t["product_version"],
                            "files_sha256": locklib.files_digest(t["files"]), "file_count": len(t["files"])}
                      for tid, t in sorted(lk["tools"].items())},
        },
        "tool_versions": tool_versions,
        "inputs": io_list(spec.get("inputs", [])),
        "outputs": io_list(spec.get("outputs", [])),
        "measurements": measurements,
        "notes": [scrub.scrub_text(n, roots) for n in spec.get("notes", [])],
    }
    return manifest


IDENTITY = REPO / "docs" / "audit" / "evidence" / "round-6-2026-11" / "m0-tool-identity.json"


def check_versions(manifest: dict, identity: dict | None) -> list[str]:
    """A tool whose SHA-256 the identity manifest names with a version must
    carry a version here too: the evidence names every build it ran by both."""
    if not identity or manifest.get("scenario") == "M0":
        return []
    known = {t["sha256"]: t for t in identity.get("tool_versions", []) if t.get("version_string")}
    return [f"$.tool_versions[{t['name']}]: version missing, but the identity manifest names {known[t['sha256']]['version_string']!r} for this SHA-256"
            for t in manifest.get("tool_versions", []) if not t.get("version_string") and t.get("sha256") in known]


def load_identity(path: Path | None = None) -> dict | None:
    p = Path(path) if path else IDENTITY
    return json.loads(p.read_text(encoding="utf-8")) if p.is_file() else None


def check_manifest(manifest: dict, identity: dict | None = None) -> list[str]:
    schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
    minischema.check_schema(schema)
    return minischema.validate(manifest, schema) + scrub.find_leaks(manifest) + check_versions(manifest, identity)


def cmd_manifest(a) -> int:
    try:
        lk = locklib.load(Path(a.lock))
        locklib.verify(lk)
    except locklib.LockError as e:
        print("LOCK DOES NOT HOLD:", *e.problems, sep="\n  ", file=sys.stderr)
        return EXIT_LOCK
    spec = json.loads(Path(a.spec).read_text(encoding="utf-8"))
    identity = load_identity(a.identity) if spec["scenario"] != "M0" else None
    manifest = build_manifest(lk, Path(a.records) if a.records else None, spec, identity,
                              scrub.basename_only(str(a.identity or IDENTITY)))
    problems = check_manifest(manifest, identity)
    if problems:
        print("MANIFEST REFUSED:", *problems, sep="\n  ", file=sys.stderr)
        return EXIT_MANIFEST
    Path(a.out).parent.mkdir(parents=True, exist_ok=True)
    Path(a.out).write_text(json.dumps(manifest, indent=1, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"manifest written: {len(manifest['tool_versions'])} tools, {len(manifest['measurements'])} measurements")
    return 0


def cmd_validate(a) -> int:
    rc = 0
    for f in a.files:
        identity = load_identity(Path(f).parent / IDENTITY.name)
        problems = check_manifest(json.loads(Path(f).read_text(encoding="utf-8")), identity)
        if problems:
            rc = EXIT_MANIFEST
            print(f"{scrub.basename_only(f)}: REFUSED", *problems, sep="\n  ", file=sys.stderr)
        else:
            print(f"{scrub.basename_only(f)}: ok")
    return rc


def cmd_selftest(a) -> int:
    import unittest
    suite = unittest.defaultTestLoader.discover(str(HERE), pattern="test_*.py", top_level_dir=str(HERE))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Version-locked measurement runner (round 6, P4)")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("lock-init")
    p.add_argument("--template", required=True)
    p.add_argument("--root", action="append", default=[], help="tool_id=absolute directory")
    p.add_argument("--out", required=True)
    p.set_defaults(fn=cmd_lock_init)
    p = sub.add_parser("lock-verify")
    p.add_argument("--lock", required=True)
    p.add_argument("--tool", action="append", default=[])
    p.set_defaults(fn=cmd_lock_verify)
    p = sub.add_parser("capture")
    p.add_argument("--lock", required=True)
    p.add_argument("--exe", required=True)
    p.add_argument("--out-dir", required=True)
    p.add_argument("--timeout", type=int, default=TIMEOUT_S)
    p.add_argument("args", nargs=argparse.REMAINDER)
    p.set_defaults(fn=cmd_capture)
    p = sub.add_parser("run")
    p.add_argument("--lock", required=True)
    p.add_argument("--scenario", required=True, help="a measurement id of scenarios.json, or S1")
    p.add_argument("--exe", required=True)
    p.add_argument("--out-dir", required=True)
    p.add_argument("--work", help="directory replaced by <WORK> in the recorded command")
    p.add_argument("--tag")
    p.add_argument("--timeout", type=int, default=3600)
    p.add_argument("args", nargs=argparse.REMAINDER)
    p.set_defaults(fn=cmd_run)
    p = sub.add_parser("manifest")
    p.add_argument("--lock", required=True)
    p.add_argument("--records")
    p.add_argument("--spec", required=True)
    p.add_argument("--identity", help="the M0 identity manifest tool versions are taken from by SHA-256 "
                                       "(default: the committed m0-tool-identity.json)")
    p.add_argument("--out", required=True)
    p.set_defaults(fn=cmd_manifest)
    p = sub.add_parser("validate")
    p.add_argument("files", nargs="+")
    p.set_defaults(fn=cmd_validate)
    p = sub.add_parser("selftest")
    p.set_defaults(fn=cmd_selftest)
    a = ap.parse_args(argv)
    try:
        return a.fn(a)
    except (ValueError, KeyError, FileNotFoundError) as e:
        print(f"error: {e}", file=sys.stderr)
        return EXIT_USAGE


if __name__ == "__main__":
    sys.exit(main())

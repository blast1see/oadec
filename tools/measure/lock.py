"""The oracle lock: which tool files, byte for byte, a measurement may run.

A lock lists, per tool, every file its include globs match under the tool's
root, with size and SHA-256. `verify` hashes the installation again; a missing,
changed or additional file is a mismatch, and the runner then refuses to run
(exit 3).

The local lock (`oracles.local.json`) holds absolute roots and machine data and
never enters the repository. The template in the repository
(`oracles.lock.example.json`) has the same shape with no roots and no hashes;
`lock-init` fills it in on the measuring machine.
"""
from __future__ import annotations

import fnmatch
import hashlib
import json
import os
import platform
import time
from pathlib import Path

LOCK_FORMAT = "oadec-oracles-lock/1"
EXIT_LOCK = 3


class LockError(Exception):
    """The lock does not hold. `problems` lists each file that differs."""

    def __init__(self, problems: list[str]):
        super().__init__(f"{len(problems)} lock problem(s)")
        self.problems = problems


def sha256_file(path: Path, chunk: int = 1 << 20) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            block = f.read(chunk)
            if not block:
                break
            h.update(block)
    return h.hexdigest()


def _matches(rel: str, include: list[str]) -> bool:
    name = rel.split("/")[-1]
    return any(fnmatch.fnmatch(name.lower(), pat.lower()) or fnmatch.fnmatch(rel.lower(), pat.lower())
               for pat in include)


def scan(root: Path, include: list[str], recursive: bool) -> dict[str, dict]:
    """Every file under `root` an include glob matches: relative path (forward
    slashes) to size, modification time and SHA-256."""
    files: dict[str, dict] = {}
    walker = root.rglob("*") if recursive else root.glob("*")
    for p in sorted(walker):
        if not p.is_file():
            continue
        rel = p.relative_to(root).as_posix()
        if not _matches(rel, include):
            continue
        st = p.stat()
        files[rel] = {
            "bytes": st.st_size,
            "mtime_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(st.st_mtime)),
            "sha256": sha256_file(p),
        }
    return files


def files_digest(files: dict[str, dict]) -> str:
    """One SHA-256 over a tool's whole file set: sorted `relpath sha256` lines.
    Path-free beyond the tool's own relative names, so it may enter the repository."""
    lines = "".join(f"{rel}\t{files[rel]['sha256']}\n" for rel in sorted(files))
    return hashlib.sha256(lines.encode()).hexdigest()


def machine_info() -> dict:
    return {
        "platform": platform.platform(),
        "machine": platform.machine(),
        "processor": platform.processor(),
        "python": platform.python_version(),
        "node": platform.node(),
    }


def init_lock(template: dict, roots: dict[str, str]) -> dict:
    """Fill a template with the roots given and the files found under them."""
    if template.get("lock_format") != LOCK_FORMAT:
        raise ValueError(f"template is not {LOCK_FORMAT}")
    lock = {
        "lock_format": LOCK_FORMAT,
        "created_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "machine": machine_info(),
        "tools": {},
        "executables": template.get("executables", {}),
    }
    missing = [t for t in template["tools"] if t not in roots]
    if missing:
        raise ValueError(f"no root given for: {', '.join(missing)}")
    for tid, spec in template["tools"].items():
        root = Path(roots[tid])
        if not root.is_dir():
            raise ValueError(f"{tid}: root is not a directory")
        files = scan(root, spec["include"], spec.get("recursive", False))
        if not files:
            raise ValueError(f"{tid}: no file matches {spec['include']}")
        lock["tools"][tid] = {
            "label": spec["label"],
            "product_version": spec.get("product_version", "unknown"),
            "token": spec["token"],
            "include": spec["include"],
            "recursive": spec.get("recursive", False),
            "root": str(root),
            "files": files,
        }
    for eid, ex in lock["executables"].items():
        tool = lock["tools"].get(ex["tool"])
        if tool is None or ex["file"] not in tool["files"]:
            raise ValueError(f"executable {eid}: {ex['tool']}/{ex['file']} is not in the lock")
    return lock


def load(path: Path) -> dict:
    with open(path, encoding="utf-8") as f:
        lock = json.load(f)
    if lock.get("lock_format") != LOCK_FORMAT:
        raise LockError([f"not a {LOCK_FORMAT} file"])
    if lock.get("example"):
        raise LockError(["this is the repository template, not a local lock: run lock-init"])
    return lock


def verify(lock: dict, only: list[str] | None = None) -> None:
    """Hash every locked tool (or only those named) again; raise LockError on
    any difference."""
    problems: list[str] = []
    for tid, tool in lock["tools"].items():
        if only and tid not in only:
            continue
        root = Path(tool.get("root", ""))
        if not tool.get("root") or not root.is_dir():
            problems.append(f"{tid}: root missing")
            continue
        now = scan(root, tool["include"], tool.get("recursive", False))
        for rel, want in tool["files"].items():
            got = now.get(rel)
            if got is None:
                problems.append(f"{tid}/{rel}: missing")
            elif got["sha256"] != want["sha256"]:
                problems.append(f"{tid}/{rel}: sha256 {got['sha256'][:12]} != locked {want['sha256'][:12]}")
            elif got["bytes"] != want["bytes"]:
                problems.append(f"{tid}/{rel}: size changed")
        for rel in sorted(set(now) - set(tool["files"])):
            problems.append(f"{tid}/{rel}: not in the lock")
    if problems:
        raise LockError(problems)


def executable(lock: dict, eid: str) -> tuple[Path, dict, dict]:
    """Absolute path, file record and tool record of a locked executable."""
    ex = lock["executables"].get(eid)
    if ex is None:
        raise LockError([f"executable {eid} is not in the lock"])
    tool = lock["tools"][ex["tool"]]
    return Path(tool["root"]) / ex["file"], tool["files"][ex["file"]], tool


def roots_by_token(lock: dict) -> dict[str, str]:
    return {tool["token"]: tool["root"] for tool in lock["tools"].values() if tool.get("root")}


def write(lock: dict, path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    with open(tmp, "w", encoding="utf-8", newline="\n") as f:
        json.dump(lock, f, indent=1, sort_keys=False)
        f.write("\n")
    os.replace(tmp, path)

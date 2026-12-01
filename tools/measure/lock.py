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
import re
import time
from pathlib import Path

LOCK_FORMAT = "oadec-oracles-lock/1"
EXIT_LOCK = 3
# A tool whose maker signs it, by its label or product name: "Dolby ..." in
# any case, after any leading space (round 7 fix 3d).
DOLBY_PRODUCT = re.compile(r"^\s*dolby\b", re.I)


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


def init_lock(template: dict, roots: dict[str, str], signature_reader: "SignatureReader | None" = None,
              continuity: dict | None = None) -> dict:
    """Fill a template with the roots given and the files found under them.

    With `signature_reader` (round 7), every locked file's Authenticode state
    is recorded, and a tool whose template names `require_signature` is
    refused (`SignatureError`, exit 3) unless each of its files is `Valid` and
    signed by that signer (the certificate subject's CN, compared exactly),
    but for the files its `signature_unsigned_by_continuity` globs name: those
    may be `NotSigned`, and must then carry the SHA-256 the `continuity` lock
    (round 6) recorded for the same tool and file. A tool with
    `require_signature: null` locks whatever its state, which is recorded.
    Without a reader the lock is made as in round 6 (no signature records),
    and a template that requires a signature is refused.
    """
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
    required = [t for t, spec in template["tools"].items() if spec.get("require_signature")]
    if any("require_signature" in spec for spec in template["tools"].values()):
        # a round 7 template (it names signers): a Dolby tool in it is never locked unsigned (fix 3c)
        unsigned = [t for t, spec in template["tools"].items()
                    if DOLBY_PRODUCT.match(spec.get("label", "")) and not spec.get("require_signature")]
        if unsigned:
            raise SignatureError([f"{t}: a Dolby tool with no require_signature in a template that names signers"
                                  for t in unsigned])
    if required and signature_reader is None:
        raise SignatureError([f"{t}: require_signature is set and no signature reader was given" for t in required])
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
        if signature_reader is not None:
            lock["tools"][tid]["require_signature"] = spec.get("require_signature")
            lock["tools"][tid]["signature_unsigned_by_continuity"] = list(
                spec.get("signature_unsigned_by_continuity", []))
    if signature_reader is not None:
        problems = []
        for tid, tool in lock["tools"].items():
            problems += _sign_tool(tid, tool, signature_reader, continuity)
        if problems:
            raise SignatureError(problems)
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


def verify(lock: dict, only: list[str] | None = None, signature_reader: "SignatureReader | None" = None) -> None:
    """Hash every locked tool (or only those named) again; raise LockError on
    any difference.

    With `signature_reader`, every file whose lock records a signature state
    is read again, and a state or signer other than the recorded one (`Valid`
    turned `HashMismatch`, another signer) is a lock problem even when the
    SHA-256 is the same.
    """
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
        if signature_reader is not None:
            signed = {rel: rec for rel, rec in tool["files"].items() if isinstance(rec.get("signature"), dict)}
            _prefetch(signature_reader, [root / rel for rel in signed if rel in now])
            for rel, rec in signed.items():
                if rel not in now:
                    continue
                was = rec["signature"]
                got = signature_reader(root / rel)
                if got.get("status") != was.get("status") or got.get("signer") != was.get("signer"):
                    problems.append(f"{tid}/{rel}: signature {got.get('status')} ({got.get('signer')}) != locked "
                                    f"{was.get('status')} ({was.get('signer')})")
    if problems:
        raise LockError(problems)


def require_readable_signature(lock: dict, eid: str) -> None:
    """Refuse (LockError, exit 3) to start an executable of a tool whose maker
    signs it when the lock could not read its signature (`unsupported`: a
    platform without Authenticode). Such a lock holds by SHA-256 alone, which
    is enough for oadec, FFmpeg or Python, not for a Dolby oracle: Dolby
    measurements run only where the signature can be read."""
    ex = lock["executables"].get(eid)
    if ex is None:
        raise LockError([f"executable {eid} is not in the lock"])
    tool = lock["tools"][ex["tool"]]
    sig = tool["files"].get(ex["file"], {}).get("signature")
    if tool.get("require_signature") and isinstance(sig, dict) and sig.get("status") == "unsupported":
        raise LockError([f"{ex['tool']}/{ex['file']}: its signature could not be read on the platform that made the "
                         "lock (unsupported); a signed tool is not started under a lock that holds by SHA-256 alone"])


def has_signatures(lock: dict) -> bool:
    """Whether the lock records signature states (made with a reader, round 7)."""
    return any(isinstance(rec.get("signature"), dict) for t in lock["tools"].values() for rec in t["files"].values())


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


# ---- Round 7: the signature gate ----------------------------------------------
#
# A locked Dolby binary must be the one Dolby signed. The SHA-256 says the file
# did not change since it was locked; the Authenticode state says it is what
# its maker shipped. A file whose bytes are not the ones its signature was made
# over reports `HashMismatch`; the SHA-256 alone would lock it without a word.
#
# Template, per tool:
#   "require_signature": "<signer name>" | null
#       the signer every locked file must be `Valid` under; null for tools that
#       are not signed by their maker (FFmpeg, truehdd, oadec, Python): their
#       state is still recorded, never required.
#   "signature_unsigned_by_continuity": ["<glob>", ...]   (optional)
#       files of a signed tool that its maker ships unsigned or signed by
#       another (the Reference Player 4.3 signs drp.exe and drpv.exe only; its
#       decoder libraries, GStreamer and plugins are unsigned, its Qt files
#       signed by Qt): they may be `NotSigned` or `Valid` under any signer,
#       and must then carry the SHA-256 the round 6 lock recorded for them.
#       A `HashMismatch` (or any other state) is refused wherever it is.
# Lock, per file: "signature": {"status", "signer", "rule"} with `rule` one of
# SIGNATURE_RULES. A lock or manifest written before round 7 has none of it,
# which reads as `not_recorded`.

SIGNATURE_STATUSES = (
    # what Get-AuthenticodeSignature reports (System.Management.Automation.SignatureStatus)
    "Valid", "UnknownError", "NotSigned", "HashMismatch", "NotTrusted", "NotSupportedFileFormat", "Incompatible",
    # what this package adds
    "unsupported",   # the platform cannot read Authenticode (Linux CI): SHA-256 only
    "not_recorded",  # written before round 7
)
SIGNATURE_RULES = (
    "required",              # require_signature names the signer; status must be Valid
    "sha256_continuity",     # signed tool's unsigned file: same SHA-256 as the round 6 lock
    "recorded",              # require_signature is null: status kept, not required
    "not_recorded",          # lock or manifest from before round 7
)


class SignatureError(LockError):
    """A file the template requires to be signed is not `Valid` under its
    signer, or an unsigned plugin's SHA-256 is not the one recorded before."""


# A signature reader takes a file and returns {"status": one of
# SIGNATURE_STATUSES, "signer": str | None, "timestamp_utc": str | None}.
# Tests inject a fake one; nothing here needs PowerShell or a Dolby tool.
SignatureReader = "Callable[[Path], dict]"


def signature_status_of(record: dict) -> str:
    """The signature state of a lock file record or a manifest tool entry;
    one written before round 7 has none and reads as `not_recorded`."""
    sig = record.get("signature")
    if isinstance(sig, dict):
        return sig.get("status", "not_recorded")
    return record.get("signature_status", "not_recorded")


def _prefetch(reader, paths: list[Path]) -> None:
    pre = getattr(reader, "prefetch", None)
    if pre is not None and paths:
        pre(paths)


def _sign_tool(tid: str, tool: dict, reader, continuity: dict | None) -> list[str]:
    """Read and judge the signature of every file of one tool; record it."""
    signer = tool.get("require_signature")
    by_continuity = tool.get("signature_unsigned_by_continuity", [])
    root = Path(tool["root"])
    _prefetch(reader, [root / rel for rel in tool["files"]])
    old = ((continuity or {}).get("tools", {}).get(tid) or {}).get("files", {})
    problems = []
    for rel, rec in tool["files"].items():
        got = reader(root / rel)
        status, who = got.get("status", "UnknownError"), got.get("signer")
        if status not in SIGNATURE_STATUSES:
            problems.append(f"{tid}/{rel}: signature state {status!r} is not one this lock knows")
            status = "UnknownError"
        if not signer:
            rule = "recorded"
        elif status == "unsupported":
            rule = "required"  # the platform cannot tell; the lock holds by SHA-256 alone (README)
        elif status == "Valid" and who == signer:
            rule = "required"
        elif status in ("NotSigned", "Valid") and any(fnmatch.fnmatch(rel.lower(), g.lower()) for g in by_continuity):
            # what the maker ships unsigned, or signed by another (the Reference
            # Player's GStreamer and Qt files): its round 6 bytes, whatever it says
            rule = "sha256_continuity"
            if continuity is None:
                problems.append(f"{tid}/{rel}: unsigned, and no round 6 lock was given to continue from")
            elif rel not in old:
                problems.append(f"{tid}/{rel}: unsigned, and the round 6 lock does not list it")
            elif old[rel]["sha256"] != rec["sha256"]:
                problems.append(f"{tid}/{rel}: unsigned, and its SHA-256 {rec['sha256'][:12]} is not the round 6 "
                                f"lock's {old[rel]['sha256'][:12]}")
        else:
            rule = "required"
            problems.append(f"{tid}/{rel}: signature {status} ({who}), Valid under {signer!r} required")
        rec["signature"] = {"status": status, "signer": who, "rule": rule}
        if getattr(reader, "source", None):
            # where the state came from: authenticode, unsupported, or a file (fix 3a)
            rec["signature"]["source"] = reader.source
        if got.get("timestamped") is not None:
            rec["signature"]["timestamped"] = got["timestamped"]
    return problems


# One PowerShell for a list of files: Get-AuthenticodeSignature reads the
# signature block of each and runs none of them. The signer is the subject's
# simple name (CN). The script goes in as -EncodedCommand, so no script file
# is run and the execution policy is neither consulted for a file nor changed
# in any scope; the list of paths is read from a JSON file named in the script.
_PS_SCRIPT = r"""
$ErrorActionPreference = 'Stop'
$paths = Get-Content -LiteralPath '@@LIST@@' -Raw -Encoding UTF8 | ConvertFrom-Json
$out = foreach ($p in $paths) {
  try {
    $s = Get-AuthenticodeSignature -LiteralPath $p
    $cn = $null
    if ($s.SignerCertificate) { $cn = $s.SignerCertificate.GetNameInfo([System.Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false) }
    [pscustomobject]@{ path = $p; status = $s.Status.ToString(); signer = $cn; timestamped = [bool]$s.TimeStamperCertificate }
  } catch {
    [pscustomobject]@{ path = $p; status = 'UnknownError'; signer = $null; timestamped = $false }
  }
}
ConvertTo-Json -InputObject @($out) -Compress -Depth 3
"""


class PowerShellSignatureReader:
    """Authenticode state with `Get-AuthenticodeSignature` (Windows PowerShell,
    `-NoProfile -NonInteractive`, stdin closed). `prefetch` reads a whole list
    in one PowerShell; a file not prefetched is read on its own."""

    source = "authenticode"

    def __init__(self, exe: str = "powershell", timeout: int = 600):
        self.exe, self.timeout, self.cache = exe, timeout, {}

    def command(self, list_path: Path) -> list[str]:
        """The PowerShell command line that reads the paths listed in `list_path`."""
        import base64
        script = _PS_SCRIPT.replace("@@LIST@@", str(list_path).replace("'", "''"))
        encoded = base64.b64encode(script.encode("utf-16-le")).decode("ascii")
        return [self.exe, "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded]

    def prefetch(self, paths: list[Path]) -> None:
        import subprocess
        import tempfile
        todo = [str(Path(p)) for p in paths if str(Path(p)) not in self.cache]
        if not todo:
            return
        with tempfile.TemporaryDirectory() as tmp:
            lst = Path(tmp) / "paths.json"
            lst.write_text(json.dumps(todo), encoding="utf-8")
            r = subprocess.run(self.command(lst), capture_output=True, text=True, timeout=self.timeout,
                               stdin=subprocess.DEVNULL)
        if r.returncode != 0:
            raise LockError([f"Get-AuthenticodeSignature failed: {r.stderr.strip()[:300]}"])
        rows = json.loads(r.stdout or "[]")
        for row in rows if isinstance(rows, list) else [rows]:
            self.cache[str(Path(row["path"]))] = {"status": row["status"], "signer": row.get("signer"),
                                                  "timestamped": row.get("timestamped")}

    def __call__(self, path: Path) -> dict:
        key = str(Path(path))
        if key not in self.cache:
            self.prefetch([Path(path)])
        return self.cache[key]


def powershell_signature_reader(path: Path) -> dict:
    """One file's Authenticode state (a reader of its own; prefer
    `PowerShellSignatureReader` for many files)."""
    return PowerShellSignatureReader()(path)


def unsupported_signature_reader(path: Path) -> dict:
    """What a platform without Authenticode reports: the lock is SHA-256 only."""
    return {"status": "unsupported", "signer": None, "timestamp_utc": None}


unsupported_signature_reader.source = "unsupported"


def file_signature_reader(path: Path):
    """A reader that answers from a JSON file: `{"<relative path or file
    name>": "<status>" | {"status": ..., "signer": ...}}`. For tests and for
    states read elsewhere; a file it does not name is `NotSigned`."""
    table = json.loads(Path(path).read_text(encoding="utf-8"))

    def read(p: Path) -> dict:
        p = Path(p)
        hit = next((table[k] for k in (p.as_posix(), p.name) if k in table), None)
        if hit is None:
            hit = next((v for k, v in table.items() if p.as_posix().endswith("/" + k)), "NotSigned")
        if isinstance(hit, str):
            hit = {"status": hit, "signer": None}
        return {"status": hit.get("status"), "signer": hit.get("signer"), "timestamp_utc": None}
    read.source = "file"  # what it answers is no reading of the file's signature
    return read


def default_signature_reader():
    """PowerShell on Windows, `unsupported` elsewhere."""
    return PowerShellSignatureReader() if os.name == "nt" else unsupported_signature_reader

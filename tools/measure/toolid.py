"""Where the Dolby tools are, and which build a measurement ran: version string
and SHA-256 of an executable, read with an identity call only.

Used by the older measurement scripts (tools/damf_key_probe.py, interop.py,
warp_roundtrip.py, capture_dolby_help.py, synth_accept.py) so that every record
they write names the tool's build, as the round 6 manifests do.
"""
from __future__ import annotations

import hashlib
import os
import re
import subprocess
from pathlib import Path

# Dolby Media Encoder 4.0 keeps its command-line encoders here (DEE 6.5.4); the
# folder of Media Encoder 3.7 (DEE 5.7.2) is gone. DME_DEE overrides.
PROGRAMS = Path(os.environ.get("ProgramFiles") or Path(os.environ.get("SystemDrive", "C:") + os.sep) / "Program Files")
DME_DEE_DEFAULT = PROGRAMS / "Dolby" / "Dolby Media Encoder" / "resources" / "dee-dir"
PLAYER_DEFAULT = PROGRAMS / "Dolby" / "Dolby Reference Player"


def dme_dee() -> Path:
    return Path(os.environ.get("DME_DEE") or DME_DEE_DEFAULT)


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def identity(exe: Path, args: tuple[str, ...] = ("--help",)) -> dict:
    """The file name, SHA-256 and version line of one tool (no path)."""
    exe = Path(exe)
    if not exe.is_file():
        return {"file": exe.name, "sha256": None, "version": None, "why": "not found"}
    try:
        r = subprocess.run([str(exe), *args], capture_output=True, text=True, errors="replace", timeout=60,
                           stdin=subprocess.DEVNULL)
        text = r.stdout + r.stderr
    except (OSError, subprocess.TimeoutExpired) as e:
        text = f"<{type(e).__name__}>"
    line = next((ln.strip() for ln in text.splitlines()
                 if re.search(r"version|Reference Player \d", ln, re.I)), None)
    return {"file": exe.name, "sha256": sha256(exe), "version": line}


def dee_identity(*tools: str) -> dict:
    root = dme_dee()
    return {t: identity(root / t) for t in tools}


def player_identity(player: Path | None = None) -> dict:
    p = Path(player or PLAYER_DEFAULT)
    out = {"drp.exe": identity(p / "drp.exe", ("--version",))}
    for plugin in ("dlbac3dec.dll", "dlbac3parse.dll", "dlbtruehddec.dll", "dlbtruehdparse.dll", "dlboar.dll"):
        f = p / "gst-plugins" / plugin
        out[plugin] = {"file": plugin, "sha256": sha256(f) if f.is_file() else None}
    return out

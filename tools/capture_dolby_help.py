"""Capture the --help output of the Dolby command-line tools into docs/dolby-tools.md."""
from __future__ import annotations

import os
import re
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "measure"))
import toolid  # noqa: E402

# Dolby Media Encoder 4.0's encoders (DEE 6.5.4; the 5.7.2 folder of Media
# Encoder 3.7 is gone) and the standalone DEE 5.2.1 (DEE_521, default `dee` at the system drive's root).
DME = toolid.dme_dee()
DEE521 = Path(os.environ.get("DEE_521") or Path(os.environ.get("SystemDrive", "C:") + os.sep) / "dee")
PLAYER = toolid.PLAYER_DEFAULT
CMDS = [
    [str(DEE521 / "dee.exe"), "--help"],
    [str(DEE521 / "dee.exe"), "--print-stages"],
    [str(DEE521 / "atmos_info.exe"), "--help"],
    [str(DEE521 / "bwf_info.exe"), "--help"],
    [str(DME / "dee_dthd_encoder.exe"), "--help"],
    [str(DME / "dee_dthd_encoder.exe"), "--morehelp", "input-format"],
    [str(DME / "dee_dthd_encoder.exe"), "--morehelp", "presentation"],
    [str(DEE521 / "dee_ddp_encoder.exe"), "--help"],
    [str(DEE521 / "dee_ddp_encoder.exe"), "--morehelp", "input-format"],
    [str(DME / "dee_ddp_encoder.exe"), "--help"],
    [str(DME / "dee_ddpjoc_encoder.exe"), "--help"],
    [str(DME / "dee_ddpjoc_encoder.exe"), "--morehelp", "input-format"],
    [str(DME / "dee_ddpjoc_encoder.exe"), "--morehelp", "examples"],
    [str(DME / "atmos_info.exe"), "--help"],
    [str(PLAYER / "drp.exe"), "--help"],
    [str(PLAYER / "drp.exe"), "--version"],
]

# Anything after this marker is written by hand and survives a recapture.
KEEP = "<!-- hand-written below -->"


def scrub(text: str) -> str:
    """Leave out what describes this installation rather than the tool: the
    licence banner DEE prints at start-up, the load and memory it reports, the
    libraries it loads, the machine's audio devices, and the home directory a
    default path was resolved against (`--temp-dir` defaults to the working
    directory)."""
    device = re.compile(r"^\s+\d+\s+.*\(\d+ channels\)\s*$")
    noise = ("Features enabled by the license:", "INFO: CPU:", "INFO: Average", "INFO: Max MEM", "INTERNAL_INFO:")
    lines = [line for line in text.split("\n") if not any(n in line for n in noise) and not device.match(line)]
    # DEE 6.5.4 prints its own folder as the default of --temp-dir and --plugin-dir
    return "\n".join(lines).replace(str(DME), "%DME_DEE%").replace(str(Path.home()), "%USERPROFILE%")


target = Path("docs/dolby-tools.md")
tail = ""
if target.exists():
    old = target.read_text(encoding="utf-8")
    if KEEP in old:
        tail = old[old.index(KEEP):]

out = ["# Dolby tool command lines on the development machine", "",
       f"Captured {time.strftime('%Y-%m-%d')} by `tools/capture_dolby_help.py`. These outputs",
       "are the ground truth for the flags used by the verification scripts.",
       "Notes below the marker at the end are written by hand and are kept.", ""]
for cmd in CMDS:
    res = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    text = scrub((res.stdout + res.stderr).replace("\r", "").strip())
    digest = toolid.sha256(Path(cmd[0])) if Path(cmd[0]).is_file() else "not found"
    out += [f"## `{Path(cmd[0]).name} {' '.join(cmd[1:])}`", "", f"SHA-256 of the executable: `{digest}`", "",
            "```text", text[:12000], "```", ""]
target.write_text("\n".join(out) + tail, encoding="utf-8")
print("wrote docs/dolby-tools.md", sum(len(x) for x in out), "chars")

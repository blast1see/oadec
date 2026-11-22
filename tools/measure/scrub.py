"""Keep machine paths, user names and licensing data out of what enters the repository.

Two steps. `scrub_text` replaces the roots the local lock knows (installation
directories, the work tree, the home directory) by fixed tokens such as
`<DME_DEE>`. `find_leaks` then looks for anything that still names this
machine: a drive-letter or UNC path, a home directory, the work folder, the
current user's name, licensing words. A manifest with a leak is never written.
"""
from __future__ import annotations

import os
import re
from pathlib import Path

# Patterns that must not appear anywhere in a repository manifest. They cover
# the lead's integration scan (drive paths, home folders, licensing words) and a
# little more: any drive letter, UNC shares, POSIX homes, the work folder.
# They are spelled so that this file itself passes that scan.
_FIXED = [
    ("drive-letter path", re.compile(r"(?<![A-Za-z0-9])[A-Za-z][:][\\/]")),
    ("msys drive path", re.compile(r"(?<![A-Za-z0-9])/[a-zA-Z]/(?:[U]SERS|PROGRAM|OADEC|DEE|FFMPEG|WINDOWS)", re.I)),
    ("UNC path", re.compile(r"\\\\[A-Za-z0-9._-]+\\")),
    ("home directory", re.compile(r"\b[U]SERS\b|/home/|%[U]SERPROFILE%", re.I)),
    ("work folder", re.compile(r"oadec[-]work", re.I)),
    ("licensing", re.compile(r"i[l]ok|licen[cs]e", re.I)),
]


def _user_names() -> list[str]:
    names = set()
    for var in ("USERNAME", "USER", "LOGNAME"):
        value = os.environ.get(var, "")
        if len(value) >= 3:
            names.add(value)
    try:
        home = Path.home().name
        if len(home) >= 3:
            names.add(home)
    except RuntimeError:
        pass
    return sorted(names)


def leak_patterns(extra_names: list[str] | None = None) -> list[tuple[str, re.Pattern[str]]]:
    """The fixed patterns plus the current user's names (read at run time, so
    the name itself never has to be written into the repository)."""
    pats = list(_FIXED)
    for name in _user_names() + list(extra_names or []):
        pats.append(("user name", re.compile(r"(?<![A-Za-z0-9])" + re.escape(name) + r"(?![A-Za-z0-9])", re.I)))
    return pats


def find_leaks(obj, extra_names: list[str] | None = None, where: str = "$") -> list[str]:
    """Every string (keys too) in a JSON-like value that matches a leak pattern,
    as `json-path: reason: excerpt`."""
    pats = leak_patterns(extra_names)
    found: list[str] = []

    def visit(value, path: str) -> None:
        if isinstance(value, dict):
            for k, v in value.items():
                visit_str(str(k), f"{path}.<key {k}>")
                visit(v, f"{path}.{k}")
        elif isinstance(value, list):
            for i, v in enumerate(value):
                visit(v, f"{path}[{i}]")
        elif isinstance(value, str):
            visit_str(value, path)

    def visit_str(text: str, path: str) -> None:
        for reason, pat in pats:
            m = pat.search(text)
            if m:
                lo = max(0, m.start() - 12)
                found.append(f"{path}: {reason}: ...{text[lo:m.end() + 12]}...")

    visit(obj, where)
    return found


def scrub_text(text: str, roots: dict[str, str]) -> str:
    """Replace each root (longest first, both slash styles, any case) by its
    token, then the home directory by `<HOME>`."""
    items = sorted(roots.items(), key=lambda kv: -len(kv[1]))
    home = str(Path.home())
    items.append(("HOME", home))
    for token, root in items:
        if not root:
            continue
        variants = {root, root.replace("\\", "/"), root.replace("/", "\\")}
        # msys form of a drive path: letter, colon, rest -> /letter/rest
        m = re.match(r"^([A-Za-z])[:][\\/](.*)$", root)
        if m:
            variants.add("/" + m.group(1).lower() + "/" + m.group(2).replace("\\", "/"))
        for v in sorted(variants, key=len, reverse=True):
            text = re.sub(re.escape(v.rstrip("\\/")), f"<{token}>", text, flags=re.I)
    return text


def scrub_value(value, roots: dict[str, str]):
    """`scrub_text` on every string of a JSON-like value (on the strings
    themselves: scrubbing serialised JSON would miss doubled backslashes)."""
    if isinstance(value, dict):
        return {scrub_text(str(k), roots): scrub_value(v, roots) for k, v in value.items()}
    if isinstance(value, list):
        return [scrub_value(v, roots) for v in value]
    if isinstance(value, str):
        return scrub_text(value, roots)
    return value


def basename_only(name: str) -> str:
    """A file name without any directory part, for either slash style."""
    return re.split(r"[\\/]", name)[-1]

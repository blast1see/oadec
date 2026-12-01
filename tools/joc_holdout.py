#!/usr/bin/env python3
"""The held-out half of the JOC measurements: which groups of tracks a fit may
look at and which it may not.

The unit that is split is the group, never the track: everything made from the
same content or the same master is one group (every encoding, bit rate,
language and cut of a film, every clip of it, every episode of a series that
shares its mix, every encoding of one ADM master), and in doubt two things are
one group. A whole group goes to `development` or to `holdout`, about 60/40.
What anything was ever fitted on, the gate clips, the two outlying objects and
whatever is of unknown content stay in development.

The repository keeps only a salted digest of each group and its side
(`tools/joc_holdout.json`); no name of a film enters it. The names, the salt
and the map from an item to its group stay in the work folder.

    python tools/joc_holdout.py build --items <private items.json> --salt-file <salt>
        --seed <n> --out tools/joc_holdout.json --private-out <private map.json>
    python tools/joc_holdout.py check --list tools/joc_holdout.json
        [--map <private map.json> --salt-file <salt>]

`check` runs before every scoring: without the map it checks the list alone;
with it, that every item's group is recomputed from its name under the salt,
is on the list, is on one side only, and that every item that must be in
development is.

Private items: `[{"item": "library:001", "name": "<file or title>",
"group_key": "<optional, overrides the name>", "dev_reason": "<optional>"}]`.

Round 7 adds a second kind of list, the freeze (`joc-holdout-freeze/1`): a
new set of held-out tracks, each cut once, before any decoder looked at it, at
a window a seeded generator chose past the first part of the track. The
repository keeps only the salted group digests, the SHA-256 and the place of
each cut, the seed and the SHA-256 of the list itself; names, paths and the
salt stay in the work folder.

    python tools/joc_holdout.py freeze --candidates <private candidates.json> --salt-file <salt>
        --seed <n> [--skip-groups 1875 --groups 1875] --cut-dir <local dir>
        --out <freeze.json> --private-out <private freeze map.json>
    python tools/joc_holdout.py check-freeze --list <freeze.json>
        [--map <private freeze map.json> --salt-file <salt>]

Private candidates: `[{"item": "r7:01", "name": "<file or title>", "stream":
"<elementary stream .ec3>", "group_key": "<optional>"}]`. The cut is made of
whole frame groups (`ec3_splice.cut`); the elementary stream is extracted
beforehand, outside this tool.

Exit codes: 0 held, 1 a check failed, 2 bad arguments.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import random
import re
import sys
from pathlib import Path

SCHEMA = 1
SIDES = ("development", "holdout")
HOLDOUT_SHARE = 0.40
# the development share of items a list may have and still be "about 60/40"
DEV_SHARE_RANGE = (0.50, 0.70)

_RES = re.compile(r"\b(2160p|1080p|720p|uhd|blu-?ray|remux|web-?dl|hybrid)\b")
_EPISODE = re.compile(r"\bs\d{1,2}e\d{1,3}\b")
_YEAR = re.compile(r"\b(19\d{2}|20[0-3]\d)\b")


def title_key(name: str) -> str:
    """The content a file or clip name stands for: its title, lower case, words
    only, without the year, the episode, the edition or the release."""
    s = Path(name).name.lower()
    s = re.sub(r"\.(mkv|mp4|m2ts|ec3|eac3|ac3|thd|mlp)$", "", s)
    s = re.sub(r"[._\-]+", " ", s)
    cut = len(s)
    for pattern in (_RES, _EPISODE):
        m = pattern.search(s)
        if m:
            cut = min(cut, m.start())
    head = s[:cut]
    years = list(_YEAR.finditer(head))
    if years:
        # the year is the last one before the release words: "1999 2019",
        # "robot runner 2049 2017"; a title that is only a year keeps it
        last = years[-1]
        if head[: last.start()].strip():
            head = head[: last.start()]
    return " ".join(re.sub(r"[^a-z0-9 ]+", "", head).split())


def group_id(salt: bytes, key: str) -> str:
    return hashlib.sha256(salt + b"\0" + key.encode("utf-8")).hexdigest()[:16]


def read_salt(path: Path) -> bytes:
    salt = path.read_bytes().strip()
    if len(salt) < 16:
        raise SystemExit(f"{path}: a salt of at least 16 bytes is needed")
    return salt


def build(args) -> int:
    items = json.loads(args.items.read_text(encoding="utf-8"))
    salt = read_salt(args.salt_file)
    groups: dict[str, dict] = {}
    for it in items:
        key = it.get("group_key") or title_key(it["name"])
        if not key:
            raise SystemExit(f"{it['item']}: no title in its name")
        g = groups.setdefault(key, {"id": group_id(salt, key), "items": [], "dev": []})
        g["items"].append(it)
        if it.get("dev_reason"):
            g["dev"].append(it["dev_reason"])
    total = len(items)
    side = {k: "development" for k, g in groups.items() if g["dev"]}
    free = sorted(k for k in groups if k not in side)
    random.Random(args.seed).shuffle(free)
    held = 0
    for k in free:
        n = len(groups[k]["items"])
        # into the holdout while it brings the holdout nearer its share
        if abs(held + n - HOLDOUT_SHARE * total) < abs(held - HOLDOUT_SHARE * total):
            side[k] = "holdout"
            held += n
        else:
            side[k] = "development"
    listing = sorted(({"group": g["id"], "side": side[k]} for k, g in groups.items()),
                     key=lambda r: r["group"])
    out = {
        "schema": SCHEMA,
        "what": "JOC measurement groups by content and common master; a group is a salted "
                "digest of its title, the names stay outside the repository (tools/joc_holdout.py)",
        "salt_sha256": hashlib.sha256(salt).hexdigest(),
        "seed": args.seed,
        "holdout_share_aimed_at": HOLDOUT_SHARE,
        "items": {"development": total - held, "holdout": held},
        "groups": listing,
    }
    args.out.write_text(json.dumps(out, indent=1) + "\n", encoding="utf-8")
    private = {"salt_sha256": out["salt_sha256"], "items": []}
    for k, g in groups.items():
        for it in g["items"]:
            private["items"].append({**it, "group_key": k, "group": g["id"], "side": side[k]})
    private["items"].sort(key=lambda r: r["item"])
    args.private_out.write_text(json.dumps(private, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"{len(groups)} groups, {total} items: {total - held} development, {held} holdout")
    return check_list(out, None, None)


def check_list(listing: dict, private: dict | None, salt: bytes | None) -> int:
    problems = []
    if listing.get("schema") != SCHEMA:
        problems.append(f"schema {listing.get('schema')}, {SCHEMA} expected")
    sides: dict[str, set] = {}
    for row in listing.get("groups", []):
        if row.get("side") not in SIDES:
            problems.append(f"group {row.get('group')}: side {row.get('side')!r}")
        if not re.fullmatch(r"[0-9a-f]{16}", str(row.get("group"))):
            problems.append(f"group {row.get('group')!r} is not a digest")
        sides.setdefault(row.get("group"), set()).add(row.get("side"))
    both = [g for g, s in sides.items() if len(s) > 1]
    if both:
        problems.append(f"{len(both)} groups on both sides: {both}")
    dupes = len(listing.get("groups", [])) - len(sides)
    if dupes:
        problems.append(f"{dupes} groups listed more than once")
    counts = listing.get("items", {})
    n = sum(counts.get(s, 0) for s in SIDES)
    if n:
        dev = counts.get("development", 0) / n
        if not DEV_SHARE_RANGE[0] <= dev <= DEV_SHARE_RANGE[1]:
            problems.append(f"development holds {dev:.0%} of the items, not about 60%")
    if private is not None:
        if private.get("salt_sha256") != listing.get("salt_sha256"):
            problems.append("the map was made with another salt than the list")
        if salt is not None and hashlib.sha256(salt).hexdigest() != listing.get("salt_sha256"):
            problems.append("the salt given is not the salt of the list")
        side_of = {g: next(iter(s)) for g, s in sides.items()}
        seen = {s: 0 for s in SIDES}
        for it in private["items"]:
            key = it.get("group_key") or title_key(it["name"])
            if "group_key" in it and it["group_key"] != key:
                problems.append(f"{it['item']}: group key differs")
            if salt is not None and group_id(salt, key) != it["group"]:
                problems.append(f"{it['item']}: its group does not come from its name under the salt")
            listed = side_of.get(it["group"])
            if listed is None:
                problems.append(f"{it['item']}: group not on the list")
                continue
            if listed != it["side"]:
                problems.append(f"{it['item']}: the map says {it['side']}, the list {listed}")
            if it.get("dev_reason") and listed != "development":
                problems.append(f"{it['item']}: must be in development ({it['dev_reason']})")
            seen[listed] += 1
        if seen != {s: counts.get(s) for s in SIDES}:
            problems.append(f"the map counts {seen}, the list {counts}")
        # two items of one title in two groups would split a group
        by_key: dict[str, set] = {}
        for it in private["items"]:
            by_key.setdefault(title_key(it["name"]), set()).add(it["group"])
        split = [k for k, gs in by_key.items() if len(gs) > 1 and k]
        if split:
            problems.append(f"{len(split)} titles in more than one group")
    for p in problems:
        print(f"FAIL {p}")
    if not problems:
        what = "list and map" if private is not None else "list"
        print(f"ok   {what}: {len(sides)} groups, no group on both sides, items {counts}")
    return 1 if problems else 0


def check(args) -> int:
    listing = json.loads(args.list.read_text(encoding="utf-8"))
    private = json.loads(args.map.read_text(encoding="utf-8")) if args.map else None
    salt = read_salt(args.salt_file) if args.salt_file else None
    return check_list(listing, private, salt)


def self_test() -> int:
    cases = {
        "1999.2019.UHD.BluRay.2160p.TrueHD.Atmos.7.1.DV.HEVC.REMUX-X.mkv": "1999",
        "Robot Runner 2049 2017 Hybrid 2160p UHD Blu-ray Remux.mkv": "robot runner 2049",
        "Show.Name.S01E03.Some.Title.2160p.WEB-DL.mkv": "show name",
        "Some Film 1994 Hybrid 2160p UHD Blu-ray Remux.mkv": "some film",
        "Some.Film.1994.UHD.BluRay.2160p.TrueHD.mkv": "some film",
    }
    bad = {k: (title_key(k), v) for k, v in cases.items() if title_key(k) != v}
    for k, (got, want) in bad.items():
        print(f"FAIL title_key({k!r}) = {got!r}, {want!r} expected")
    if not bad:
        print(f"ok   title_key: {len(cases)} cases")
    return 1 if bad else 0


# ---- round 7: the freeze -----------------------------------------------------

FREEZE_SCHEMA = "joc-holdout-freeze/1"
# 1875 groups of six-block 48 kHz frames are one minute; the window starts past
# it and is one minute long unless the call says otherwise (the call is recorded).
FREEZE_SKIP_GROUPS = 1875
FREEZE_GROUPS = 1875


def _canonical(doc: dict) -> bytes:
    return json.dumps(doc, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode()


def freeze_list_sha256(listing: dict) -> str:
    """SHA-256 of the list without its own hash: canonical JSON, keys sorted."""
    return hashlib.sha256(_canonical({k: v for k, v in listing.items() if k != "list_sha256"})).hexdigest()


def _window(seed: int, group: str, ordinal: int, n_groups: int, skip: int, length: int) -> int | None:
    """The first group of an item's cut: drawn by a generator seeded with the
    list's seed, the item's group and its place in the group, so the draw of
    one item does not depend on which other items the list holds."""
    last = n_groups - length
    if last < skip:
        return None
    rng = random.Random(hashlib.sha256(f"{seed}:{group}:{ordinal}".encode()).digest())
    return rng.randint(skip, last)


def _splice_module():
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import ec3_splice  # noqa: PLC0415

    return ec3_splice


def freeze(candidates: list[dict], salt: bytes, seed: int, skip: int, length: int,
           cut_dir: Path) -> tuple[dict, dict]:
    """The public freeze list and the private map; the cuts are written to `cut_dir`."""
    splice = _splice_module()
    cut_dir.mkdir(parents=True, exist_ok=True)
    by_group: dict[str, list[dict]] = {}
    private_items, refused = [], 0
    ordinal: dict[str, int] = {}
    for it in candidates:
        key = it.get("group_key") or title_key(it["name"])
        if not key:
            raise SystemExit(f"{it['item']}: no title in its name")
        gid = group_id(salt, key)
        k = ordinal.get(gid, 0)
        ordinal[gid] = k + 1
        data = Path(it["stream"]).read_bytes()
        first = _window(seed, gid, k, len(splice.groups_of(data)), skip, length)
        if first is None:
            refused += 1
            private_items.append({**it, "group_key": key, "group": gid, "refused": "too short for the window"})
            continue
        clip, _ = splice.cut(data, first, length)
        digest = hashlib.sha256(clip).hexdigest()
        path = cut_dir / f"{gid}-{k}.ec3"
        path.write_bytes(clip)
        by_group.setdefault(gid, []).append({"from_group": first, "groups": length, "bytes": len(clip),
                                              "sha256": digest})
        private_items.append({**it, "group_key": key, "group": gid, "cut": str(path), "cut_sha256": digest})
    listing = {
        "schema": FREEZE_SCHEMA,
        "what": "JOC holdout of round 7, frozen before any decoder looked at it: salted group digests, "
                "the SHA-256 and place of each cut, the seed; the names stay outside the repository "
                "(tools/joc_holdout.py freeze)",
        "salt_sha256": hashlib.sha256(salt).hexdigest(),
        "seed": seed,
        "window": {"skip_groups": skip, "groups": length},
        "groups": [{"group": g, "cuts": by_group[g]} for g in sorted(by_group)],
        "refused_too_short": refused,
    }
    listing["list_sha256"] = freeze_list_sha256(listing)
    private = {"salt_sha256": listing["salt_sha256"], "list_sha256": listing["list_sha256"],
               "items": sorted(private_items, key=lambda r: r["item"])}
    return listing, private


def check_freeze(listing: dict, private: dict | None, salt: bytes | None) -> list[str]:
    problems = []
    if listing.get("schema") != FREEZE_SCHEMA:
        problems.append(f"schema {listing.get('schema')!r}, {FREEZE_SCHEMA} expected")
    if listing.get("list_sha256") != freeze_list_sha256(listing):
        problems.append("the list is not the list its hash was taken of")
    seen = set()
    for row in listing.get("groups", []):
        g = row.get("group")
        if not re.fullmatch(r"[0-9a-f]{16}", str(g)):
            problems.append(f"group {g!r} is not a digest")
        if g in seen:
            problems.append(f"group {g} listed more than once")
        seen.add(g)
        for c in row.get("cuts", []):
            if not re.fullmatch(r"[0-9a-f]{64}", str(c.get("sha256"))):
                problems.append(f"group {g}: a cut without a SHA-256")
    if private is not None:
        if private.get("list_sha256") != listing.get("list_sha256"):
            problems.append("the map belongs to another list")
        if salt is not None and hashlib.sha256(salt).hexdigest() != listing.get("salt_sha256"):
            problems.append("the salt given is not the salt of the list")
        cuts = {(row["group"], c["sha256"]) for row in listing.get("groups", []) for c in row["cuts"]}
        for it in private.get("items", []):
            if salt is not None and group_id(salt, it["group_key"]) != it["group"]:
                problems.append(f"{it['item']}: its group does not come from its key under the salt")
            if it.get("refused"):
                continue
            if (it["group"], it["cut_sha256"]) not in cuts:
                problems.append(f"{it['item']}: its cut is not on the list")
            p = Path(it["cut"])
            if not p.is_file():
                problems.append(f"{it['item']}: the cut file is missing")  # round 7 fix 5
            elif hashlib.sha256(p.read_bytes()).hexdigest() != it["cut_sha256"]:
                problems.append(f"{it['item']}: the cut file changed since the freeze")
    return problems


def freeze_cmd(args) -> int:
    candidates = json.loads(args.candidates.read_text(encoding="utf-8"))
    listing, private = freeze(candidates, read_salt(args.salt_file), args.seed, args.skip_groups,
                              args.groups, args.cut_dir)
    args.out.write_text(json.dumps(listing, indent=1) + "\n", encoding="utf-8")
    args.private_out.write_text(json.dumps(private, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    n = sum(len(r["cuts"]) for r in listing["groups"])
    print(f"frozen: {len(listing['groups'])} groups, {n} cuts, {listing['refused_too_short']} too short; "
          f"list {listing['list_sha256']}")
    return 1 if check_freeze(listing, private, None) else 0


def check_freeze_cmd(args) -> int:
    listing = json.loads(args.list.read_text(encoding="utf-8"))
    private = json.loads(args.map.read_text(encoding="utf-8")) if args.map else None
    salt = read_salt(args.salt_file) if args.salt_file else None
    problems = check_freeze(listing, private, salt)
    for p in problems:
        print(f"FAIL {p}")
    if not problems:
        print(f"ok   freeze {listing['list_sha256'][:16]}: {len(listing['groups'])} groups")
    return 1 if problems else 0


def freeze_self_test() -> int:
    """A freeze of made-up titles over a fixture of the repository: the public
    list names none of them, its hash holds, a changed list is caught, the cuts
    are the bytes `ec3_splice.cut` gives for the window recorded, the same seed
    gives the same list, and a track too short for the window is refused."""
    import tempfile  # noqa: PLC0415

    splice = _splice_module()
    fixture = (Path(__file__).resolve().parent.parent / "crates" / "oadec-cli" / "tests" / "fixtures"
               / "authored-scene.ec3")
    problems = []
    with tempfile.TemporaryDirectory() as tmp:
        salt = b"self-test salt, not a real one"
        names = ["Zz Made Up Title 2001 2160p.mkv", "Qq Other Made Up 1999.mkv", "Zz Made Up Title 2001 1080p.mkv"]
        cands = [{"item": f"t:{i}", "name": n, "stream": str(fixture)} for i, n in enumerate(names)]
        listing, private = freeze(cands, salt, 7, 5, 10, Path(tmp) / "a")
        again, _ = freeze(cands, salt, 7, 5, 10, Path(tmp) / "b")
        text = json.dumps(listing)
        if any(w in text.lower() for w in ("made up", "zz ", "qq ", ".mkv", tmp.lower())):
            problems.append("the public list names a title or a path")
        if listing != again:
            problems.append("the same seed gave another list")
        if sorted(len(r["cuts"]) for r in listing["groups"]) != [1, 2]:
            problems.append(f"cuts per group {[len(r['cuts']) for r in listing['groups']]}, [1, 2] expected")
        found = check_freeze(listing, private, salt)
        if found:
            problems.append(f"a sound freeze fails its check: {found}")
        # a cut file that is gone is not a cut that kept its bytes (round 7 fix 5)
        gone = next(it for it in private["items"] if not it.get("refused"))
        kept = Path(gone["cut"]).read_bytes()
        Path(gone["cut"]).unlink()
        if not any("missing" in p for p in check_freeze(listing, private, salt)):
            problems.append("a freeze whose cut file is missing passes its check")
        Path(gone["cut"]).write_bytes(kept)
        data = fixture.read_bytes()
        for row in listing["groups"]:
            for c in row["cuts"]:
                clip, _ = splice.cut(data, c["from_group"], c["groups"])
                if hashlib.sha256(clip).hexdigest() != c["sha256"] or c["from_group"] < 5:
                    problems.append("a cut is not the window it records")
        tampered = json.loads(text)
        tampered["seed"] = 8
        if not check_freeze(tampered, None, None):
            problems.append("a changed list passes its check")
        short, _ = freeze([{"item": "t:9", "name": "Short Made Up 2002.mkv", "stream": str(fixture)}],
                          salt, 7, 60, 10, Path(tmp) / "c")
        if short["refused_too_short"] != 1 or short["groups"]:
            problems.append("a track too short for the window was not refused")
    for p in problems:
        print(f"FAIL freeze: {p}")
    if not problems:
        print("ok   freeze: names stay out, hash holds, change caught, cuts match, seed repeats, short refused")
    return 1 if problems else 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Group-wise holdout of the JOC measurements.")
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--items", type=Path, required=True)
    b.add_argument("--salt-file", type=Path, required=True)
    b.add_argument("--seed", type=int, required=True)
    b.add_argument("--out", type=Path, required=True)
    b.add_argument("--private-out", type=Path, required=True)
    c = sub.add_parser("check")
    c.add_argument("--list", type=Path, default=Path(__file__).resolve().parent / "joc_holdout.json")
    c.add_argument("--map", type=Path)
    c.add_argument("--salt-file", type=Path)
    f = sub.add_parser("freeze")
    f.add_argument("--candidates", type=Path, required=True)
    f.add_argument("--salt-file", type=Path, required=True)
    f.add_argument("--seed", type=int, required=True)
    f.add_argument("--skip-groups", type=int, default=FREEZE_SKIP_GROUPS)
    f.add_argument("--groups", type=int, default=FREEZE_GROUPS)
    f.add_argument("--cut-dir", type=Path, required=True)
    f.add_argument("--out", type=Path, required=True)
    f.add_argument("--private-out", type=Path, required=True)
    cf = sub.add_parser("check-freeze")
    cf.add_argument("--list", type=Path, required=True)
    cf.add_argument("--map", type=Path)
    cf.add_argument("--salt-file", type=Path)
    sub.add_parser("self-test")
    args = ap.parse_args()
    if args.cmd == "build":
        return build(args)
    if args.cmd == "check":
        return check(args)
    if args.cmd == "freeze":
        return freeze_cmd(args)
    if args.cmd == "check-freeze":
        return check_freeze_cmd(args)
    return self_test() | freeze_self_test()


if __name__ == "__main__":
    sys.exit(main())

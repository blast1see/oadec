#!/usr/bin/env python3
"""Compare OADEC object files with the object_dump reader's JSONL and i32le."""

import argparse
from collections import Counter, defaultdict
from contextlib import nullcontext
from dataclasses import dataclass
from decimal import Decimal
from functools import lru_cache
from itertools import zip_longest
import json
from pathlib import Path
import re
import struct
import sys
import xml.etree.ElementTree as ET

import numpy as np


BED = dict(zip(
    "L R C LFE Lss Rss Lrs Rrs Lfh Rfh Lts Rts Lrh Rrh Lw Rw LFE2".split(),
    "L R C LFE Ls Rs Lb Rb Tfl Tfr Tsl Tsr Tbl Tbr Lw Rw LFE2".split(),
))
CONFORMED = set("L R C LFE Ls Rs Lb Rb Tsl Tsr".split())
# Room-centric DirectSpeakers positions (Master ADM profile tables 9 and 10).
SPEAKER_POS = {
    "L": (-1, 1, 0), "R": (1, 1, 0), "C": (0, 1, 0), "LFE": (-1, 1, -1),
    "Ls": (-1, 0, 0), "Rs": (1, 0, 0), "Lb": (-1, -1, 0), "Rb": (1, -1, 0),
    "Tsl": (-1, 0, 1), "Tsr": (1, 0, 1),
}
BED_IDS = dict(zip(
    "L R C LFE Ls Rs Lb Rb Tsl Tsr Tfl Tfr Tbl Tbr Lw Rw LFE2".split(),
    [*range(10), *range(130, 137)],
))
ZONE_NAMES = ["all", "no back", "no sides", "center back", "screen only", "surround only"]
WARP = ["normal", "warping", "ProLogicIIx", "LoRo"]
# docs/schemas/loss-report.schema.json, x-oadec-kind-class.
LOSS_CLASSES = {
    **dict.fromkeys(("ramp-replaced", "importance-omitted", "bed-event-dropped",
                     "bed-gain-dropped", "screen-reference-dropped", "trim-bypass-dropped"),
                    "profile-reduction"),
    **dict.fromkeys(("distance-dropped", "divergence-dropped", "trim-config-dropped",
                     "additional-table-data-dropped", "alternate-object-data-dropped",
                     "unknown-element-dropped", "bed-distribute-dropped", "reserved-data-dropped"),
                    "unrepresentable"),
    **dict.fromkeys(("warp-mode-dropped", "size-axes-collapsed", "late-first-event-held",
                     "same-position-superseded", "event-beyond-end-dropped", "reserved-zone-read-as-all"),
                    "approximation"),
    **dict.fromkeys(("isf-dropped", "out-of-order-written-as-is", "non-profile-sample-rate"),
                    "declared-loss"),
}


def element_id(track):
    kind, key = track
    if kind == "bed":
        return BED_IDS[key]
    return 10 + key if kind == "object" else key


def require(condition, message):
    if not condition:
        raise ValueError(message)


class Audit:
    def __init__(self):
        self.counts = Counter()
        self.losses = Counter()
        self.loss_examples = {}
        self.loss_sites = defaultdict(set)
        self.ramp_sources = Counter()
        self.differences = []
        self.source_errors = None
        self.frames = 0
        self.events = 0
        self.rounded_ends = 0

    def diff(self, kind, at, expected, found, count=1):
        self.counts[kind] += count
        if len(self.differences) < 20:
            self.differences.append(dict(kind=kind, at=at, expected=expected, found=found))

    def check(self, kind, at, expected, found):
        if expected != found:
            self.diff(kind, at, expected, found)

    def lose(self, kind, at, count=1):
        self.losses[kind] += count
        self.loss_examples.setdefault(kind, at)
        if isinstance(at, int):
            site = (0, at)
        elif isinstance(at[0], tuple):
            site = (element_id(at[0]), at[1])
        else:
            site = (element_id(at), 0)
        self.loss_sites[kind].add(site)

    def report(self, ledger):
        for kind in sorted(self.losses.keys() | ledger.keys()):
            count = self.losses[kind]
            found = ledger.get(kind, 0)
            if found < count:
                self.diff("unnamed-loss", self.loss_examples[kind],
                          {kind: count}, {kind: found}, count - found)
            elif found > count:
                self.diff("excess-loss", self.loss_examples.get(kind),
                          {kind: count}, {kind: found}, found - count)
        return dict(total=sum(self.counts.values()), counts=dict(self.counts),
                    differences=self.differences, frames=self.frames, events=self.events,
                    source_errors=self.source_errors, rounded_ends=self.rounded_ends,
                    observed_losses=dict(self.losses),
                    declared_losses=ledger)


def unpack(file, fmt):
    return struct.unpack(fmt, file.read(struct.calcsize(fmt)))


@dataclass(frozen=True)
class Audio:
    path: Path
    start: int
    size: int
    rate: int
    channels: int
    little: bool

    @property
    def frames(self):
        return self.size // (self.channels * 3)


def caf(audit, path):
    # Apple CAF, Audio Description and Audio Data chunks; no RIFF padding.
    size = path.stat().st_size
    with path.open("rb") as f:
        require(unpack(f, ">4sHH") == (b"caff", 1, 0), "invalid CAF header")
        desc = data = None
        while f.tell() < size:
            tag, length = unpack(f, ">4sq")
            start = f.tell()
            if length == -1 and tag == b"data":
                audit.diff("caf-open-size", None, size - start, length)
                length = size - start
            require(0 <= length <= size - start, f"truncated CAF {tag!r}")
            if tag == b"desc":
                require(desc is None and length == 32, "invalid CAF description")
                desc = unpack(f, ">d4sIIIII")
            elif tag == b"data":
                require(data is None and length >= 4, "invalid CAF data")
                unpack(f, ">I")  # edit count
                data = start + 4, length - 4
            f.seek(start + length)
    require(desc is not None and data is not None, "CAF requires desc and data")
    rate, codec, flags, packet, frames, channels, bits = desc
    require(codec == b"lpcm" and flags in (0, 2) and bits == 24 and frames == 1
            and rate > 0 and int(rate) == rate and channels > 0 and packet == channels * 3
            and data[1] % packet == 0, "unsupported CAF PCM description")
    audit.check("caf-endian", None, "big", "little" if flags & 2 else "big")
    return Audio(path, *data, int(rate), channels, bool(flags & 2))


def bwf(path):
    # EBU Tech 3306 / ITU-R BS.2088: ds64 substitutes sizes for sentinel fields.
    size = path.stat().st_size
    with path.open("rb") as f:
        magic, end, form = unpack(f, "<4sI4s")
        require(magic in (b"RIFF", b"RF64", b"BW64") and form == b"WAVE", "invalid BWF header")
        data_size = sample_count = None
        extensions = defaultdict(list)
        if magic != b"RIFF":
            require(end == 0xFFFFFFFF, "invalid large WAVE size sentinel")
            tag, length = unpack(f, "<4sI")
            start = f.tell()
            require(tag == b"ds64" and 28 <= length <= size - start, "invalid ds64")
            end, data_size, sample_count, entries = unpack(f, "<QQQI")
            require(28 + entries * 12 <= length, "truncated ds64 table")
            for _ in range(entries):
                key, value = unpack(f, "<4sQ")
                extensions[key].append(value)
            f.seek(start + length + length % 2)
        require(end + 8 == size, "BWF size does not match file length")
        chunks = {}
        required = {b"fmt ", b"data", b"axml", b"chna", b"dbmd"}
        while f.tell() < size:
            tag, length = unpack(f, "<4sI")
            if length == 0xFFFFFFFF:
                if tag == b"data" and data_size is not None:
                    length = data_size
                else:
                    require(extensions[tag], f"missing ds64 size for {tag!r}")
                    length = extensions[tag].pop(0)
            start = f.tell()
            stop = start + length + length % 2
            require(stop <= size, f"truncated BWF {tag!r}")
            if tag in required or tag == b"bext":
                require(tag not in chunks, f"duplicate BWF {tag!r}")
                chunks[tag] = (start, length)
            f.seek(stop)
        require(required <= chunks.keys(), "missing required BWF chunk")
        start, length = chunks[b"fmt "]
        require(length >= 16, "short BWF fmt")
        f.seek(start)
        codec, channels, rate, byte_rate, align, bits = unpack(f, "<HHIIHH")
        require(codec == 1 and bits == 24 and channels > 0 and rate > 0
                and align == channels * 3 and byte_rate == rate * align, "unsupported BWF PCM fmt")
    data = Audio(path, *chunks[b"data"], rate, channels, True)
    require(data.size % align == 0, "partial BWF PCM frame")
    if data_size is not None:
        require(data_size == data.size and sample_count == data.frames, "ds64 disagrees with PCM")
    return data, chunks


def read_chunk(audio, chunks, tag):
    start, length = chunks[tag]
    with audio.path.open("rb") as file:
        file.seek(start)
        return file.read(length)


def compare_pcm(audit, pcm, audio, source, tracks, frames):
    audit.check("pcm-length", None, frames, audio.frames)
    audit.check("column-count", None, len(tracks), audio.channels)
    if len(tracks) != audio.channels:
        return
    indices = [source.index(t) if t in source else len(source) for t in tracks]
    remaining = min(frames, audio.frames)
    # Both the raw reference and the output PCM use a bounded working set.
    batch = max(1, (1 << 20) // max(len(source), len(tracks)))
    with audio.path.open("rb") as f:
        f.seek(audio.start)
        for first in range(0, remaining, batch):
            n = min(batch, remaining - first)
            raw = np.frombuffer(pcm.read(n * len(source) * 4), "<i4").reshape(n, len(source))
            expect = np.zeros((n, len(source) + 1), dtype=np.int32)
            expect[:, :-1] = raw
            expect = expect[:, indices]
            value = np.frombuffer(f.read(3 * n * audio.channels), np.uint8).reshape(n, -1, 3)
            high, mid, low = (2, 1, 0) if audio.little else (0, 1, 2)
            signed = value[:, :, high].view(np.int8).astype(np.int32)
            actual = (signed << 16) | (value[:, :, mid].astype(np.int32) << 8) | value[:, :, low]
            mask = expect != actual
            count = int(np.count_nonzero(mask))
            if count:
                room = max(0, 20 - len(audit.differences))
                for index in np.flatnonzero(mask.ravel())[:room]:
                    row, col = divmod(int(index), audio.channels)
                    audit.diff("pcm", [first + row, col], int(expect[row, col]), int(actual[row, col]))
                audit.counts["pcm"] += count - min(count, room)
    audit.frames = remaining


def identity(column):
    return (column[0], column[-1]) if column[0] == "bed" else tuple(column[:2])


def json_lines(path):
    with path.open(encoding="utf-8") as f:
        for line in f:
            yield json.loads(line)


def read_dump(path, audit, keep_all=False):
    records = json_lines(path)
    # Findings can arrive before the reader knows its columns.
    config = next((r for r in records
                   if not (isinstance(r, dict) and r.get("event") == "finding")), {})
    require(isinstance(config, dict) and config.get("event") == "opened"
            and config.get("schema") == 1, "invalid dump header")
    require(config["first"] == config["section"] == 0 and config["rate"] > 0, "unsupported dump clock")
    instances = {column[1] for column in config["columns"] if column[0] == "bed"}
    if len(instances) > 1:
        # OADEC writes one bed. Distinct recorded channels still compare, but
        # their grouping into source bed instances cannot be recovered.
        audit.lose("bed-instance-assignment-dropped", 0, len(instances) - 1)
    columns = [identity(c) for c in config["columns"]]
    require(columns and len(columns) == len(set(columns)), "invalid or ambiguous dump columns")
    config["columns"] = columns
    scale = 2 if config["codec"] == "TrueHd" and config["rate"] in (88200, 96000) else 1
    current, extras = {}, {}
    events, trims = [], []
    frames = payloads = 0
    end = None
    first_whole = None
    first_payload = None
    last_unmatched = None
    last_payload_fields = {}
    for record in records:
        require(end is None, "extra data after dump end")
        require(isinstance(record, dict), "dump record must be an object")
        kind = record["event"]
        if kind == "pcm":
            require(record["first"] == frames and record["frames"] > 0, "discontinuous dump PCM")
            frames += record["frames"]
        elif kind == "oamd":
            payloads += 1
            payload = record["payload"]
            elements = [md["body"] for md in payload["elements"]]
            obj = next((e for e in elements if e["type"] == "object"), None)
            trim = next((e for e in elements if e["type"] == "trim"), None)
            ext = None
            if obj is not None:
                # Only element 5 in the first object set modifies its position.
                for e in elements[elements.index(obj) + 1:]:
                    if e["type"] == "object":
                        break
                    if e["type"] == "extended":
                        ext = e
                        break
            # ETSI TS 103 420 §§5.3, 5.5.7; docs/oamd.md, Timing.
            start = record["base"] + record["offset"] // scale * scale
            if obj is not None:
                start += obj["sample_offset"] * scale
            audit.check("dump-clock", [record["unit"], record["ordinal"]], start, record["first"])
            if payloads == 1:
                first_payload = (trim,)
            if first_whole is None and record["size_ok"]:
                first_whole = (trim,)
            if trim is not None:
                if not trims or trims[-1][1] != trim:
                    trims.append((start, trim))
            fields = {
                "bed-distribute-dropped": payload["distribute"],
                "reserved-data-dropped": (bool(payload["reserved"]) or not payload["padding_zero"]
                    or any(not e["padding_zero"] for e in payload["elements"])
                    or bool(trim and (trim["reserved"] or trim["mode"] == 3
                        or any(any(v is not None for v in c["reserved"]) for c in trim["configs"])))
                    or bool(obj and obj["reserved"]) or bool(ext and ext["reserved"])),
                "unknown-element-dropped": tuple(sorted({e["id"] for e in payload["elements"]
                    if e["body"]["type"] == "unknown"})),
                "alternate-object-data-dropped": (any(e["alternate"] not in (None, 0)
                    for e in payload["elements"]) or
                    sum(e["type"] == "object" for e in elements) > 1 or
                    sum(e["type"] == "trim" for e in elements) > 1 or
                    sum(e["type"] == "extended" for e in elements) > int(ext is not None)),
            }
            for name, value in fields.items():
                if value and value != last_payload_fields.get(name):
                    audit.lose(name, start)
            last_payload_fields = fields
            if obj is None:
                continue
            beds = [("bed", channel) for bed in payload["beds"] for channel in bed]
            objects = [("object", i) for i in range(payload["dynamic"])]
            isf_count = payload["object_count"] - len(beds) - len(objects)
            layout = beds + [("isf", i) for i in range(isf_count)] + objects
            require(len(layout) == len(obj["updates"]), "dump OAMD object count disagrees with updates")
            if layout != columns or record["matched"] != len(columns):
                if layout != last_unmatched:
                    audit.diff("unmatched-oamd-assignment", start, columns, layout)
                last_unmatched = layout
                continue
            last_unmatched = None
            restatement = obj["sample_offset"] == 0 and all(t == [0, 0] for t in obj["timing"])
            for block, (offset, ramp) in enumerate(obj["timing"]):
                sample = start + 32 * scale * offset
                for i, (track, updates) in enumerate(zip(layout, obj["updates"])):
                    b = updates[block]
                    inactive, in_bed, gain, priority, pos, zone, elevation, snap, size, screen, distance, table, reserved = b
                    bypass = trim and (trim["bypass"][i] if trim["bypass"] is not None else trim["mode"] == 1)
                    if track[0] == "isf":
                        if table and extras.get(track) != table:
                            audit.lose("additional-table-data-dropped", [track, sample])
                        extras[track] = table
                        continue
                    if bool(in_bed) != (track[0] == "bed"):
                        audit.diff("oamd-assignment", [track, sample], track[0] == "bed", in_bed)
                    # TS 103 420 table 18: asymmetrical signed dB quantizer.
                    if gain is None:
                        db = "-inf"
                    else:
                        db = 0 if gain == -1 else (15 if gain <= 14 else 14) - gain
                    state = dict(active=not inactive, gain=db, importance=priority / 32,
                                 ramp=ramp * scale, bypass=bool(bypass))
                    divergence = 0
                    if track[0] == "object":
                        steps = ext["precision"][i][block] if ext and ext["precision"] is not None else [0, 0, 0]
                        if ext and ext["divergence"] is not None:
                            divergence = ext["divergence"][i][block]
                        state.update(pos=position(tuple(pos), tuple(steps)), zones=zone, size=tuple(size),
                                     elevation=elevation, snap=snap, screen=screen[0] if screen else 0,
                                     depth=screen[1] if screen else 0.25)
                    previous = current.get(track)
                    changed = keep_all or previous is None or any(
                        previous[k] != v for k, v in state.items() if k != "ramp" or not restatement)
                    at = [track, sample]
                    hidden = (distance, divergence, table, reserved)
                    old = extras.get(track, (None, 0, [], False))
                    for name, value, was in zip(("distance-dropped", "divergence-dropped",
                                                 "additional-table-data-dropped", "reserved-data-dropped"),
                                                hidden, old):
                        if value and (changed or value != was):
                            audit.lose(name, at)
                    extras[track] = hidden
                    if changed:
                        events.append((track, sample, state))
                        if zone >= 6 and track[0] == "object":
                            audit.lose("reserved-zone-read-as-all", at)
                        if track[0] == "object" and len(set(size)) > 1:
                            audit.lose("size-axes-collapsed", at)
                    current[track] = state
        elif kind == "end":
            end = record
        else:
            require(kind == "finding", f"unknown dump record {kind!r}")
    require(end is not None and end["frames"] == frames and end["payloads"] == payloads,
            "missing or inconsistent dump end")
    require(type(end["errors"]) is int and end["errors"] >= 0, "invalid dump source error count")
    audit.source_errors = end["errors"]
    require(not end["stop"], f"object stream stopped before completion: {end['stop']}")
    config["frames"] = frames
    return config, events, trims, (first_whole if config["codec"] == "TrueHd" else first_payload)


@lru_cache(maxsize=65536)
def position(code, steps):
    # TS 103 420 table 14 and §5.5.13: five substeps per standard step.
    # docs/oamd.md and the ADM conformance matrix describe the normalized room
    # axes. Evaluate each room coordinate in the file's float32 domain before
    # converting from the room origin to the Cartesian centre and reversing Y.
    x, y, z = [float(np.clip(np.float32(c / d) + np.float32(s / (5 * d)), low, 1))
               for c, s, d, low in zip(code, steps, (62, 62, 15), (0, 0, -1))]
    return (float(np.float32(2 * x - 1)), float(np.float32(1 - 2 * y)), z)


def decimal(value):
    number = Decimal(value)
    require(number.is_finite(), f"nonfinite value {value!r}")
    return number


def printed(audit, kind, at, expected, raw, places=None):
    """Compare a DAMF round-trip float or an ADM fixed-place decimal."""
    actual = decimal(raw)
    if places is None:
        # OADEC writes the shortest float32 round-trip value in DAMF. Another
        # decimal that rounds to the same float32 is not what it writes.
        text = np.format_float_positional(np.float32(expected), unique=True, trim="-")
        if actual != decimal(text):
            audit.diff(kind, at, text, raw)
        return
    step = Decimal(1).scaleb(-places)
    require(actual == actual.quantize(step), f"unexpected precision in {raw!r}")
    if abs(Decimal.from_float(float(expected)) - actual) > step / 2:
        audit.diff(kind, at, expected, raw)


def timecode(value):
    match = re.fullmatch(r"(\d+):([0-5]\d):([0-5]\d\.\d{5})", value)
    require(match is not None, f"invalid ADM timecode {value!r}")
    h, m, s = match.groups()
    return Decimal(int(h) * 3600 + int(m) * 60) + decimal(s)


def time_check(audit, kind, at, samples, parsed, rate, places):
    # Compare the decimal's own rounding interval in sample units. This
    # avoids a second rounding to a sample (ambiguous at higher rates).
    if abs(parsed * rate - samples) > Decimal(rate).scaleb(-places) / 2:
        audit.diff(kind, at, samples, float(parsed * rate))


def block_end(audit, at, start, duration, after, stop, rate):
    # A block ends at the printed start of the next (`after`), the last one at
    # the printed end of the audio. Up to 0.22.0 the length was rounded by
    # itself: its end is then a unit of the last digit off, and is counted.
    unit = Decimal(1).scaleb(-5)
    end = start + duration
    if after is None:
        if abs(end * rate - stop) <= rate * unit / 2:
            return
        after = Decimal(stop) / rate
    elif end == after:
        return
    alone = abs(duration * rate - (stop - at[2])) <= rate * unit / 2
    if alone and abs(end - after) <= unit:
        audit.rounded_ends += 1
    else:
        audit.diff("duration", at, float((after - start) * rate), float(duration * rate))


def key_values(path):
    with path.open(encoding="utf-8") as f:
        for line in f:
            if not line.strip():
                continue
            match = re.fullmatch(r"( *)(- )?([\w]+):[ \t]*(.*?)\s*", line)
            require(match is not None, f"invalid DAMF line {line.strip()!r}")
            spaces, item, key, value = match.groups()
            yield len(spaces), bool(item), key, value


DAMF_PRESENTATION = {
    "simplified", "metadata", "audio", "offset", "fps", "ffoa", "scBedConfiguration",
    "creationTool", "creationToolVersion", "warpMode", "trimMode", "bedInstances", "objects",
}
DAMF_TRIM_FIELDS = {
    "autoTrim", "centerTrim", "surroundTrim", "heightTrim",
    "frontBackBalanceOverheadFloor", "frontBackBalanceListener",
}
BED_EVENT = {"active", "gain", "importance", "rampLength", "trimBypass"}
OBJECT_EVENT = BED_EVENT | {"pos", "zones", "snap", "elevation", "size", "screenFactor", "depthFactor"}


def field_names(audit, at, allowed, fields):
    for field in sorted(set(fields) - allowed):
        audit.diff("unknown-field", at, sorted(allowed), field)


def unquoted(value):
    """The name of a file in a DAMF header, which is in quotes where YAML needs them."""
    if value and value[0] == "'" and value[-1] == "'" and len(value) > 1:
        return value[1:-1].replace("''", "'")
    return json.loads(value) if value.startswith('"') else value


def damf_header(audit, path):
    # DAMF is a line-oriented YAML subset. Parse the presentation, bed and
    # object lists by indentation, and verify the standard element identities.
    fields, tracks, ids, trims = {}, [], {}, {}
    section = speaker = trim_name = None
    top = {}
    for indent, item, key, value in key_values(path):
        if indent == 0 and not item and key in {"version", "presentations"}:
            require(key not in top, f"duplicate DAMF header field {key}")
            top[key] = value
        elif (indent, item, key) == (2, True, "type"):
            require("type" not in fields, "duplicate DAMF presentation")
            fields[key] = value
        elif indent == 4 and not item and key in DAMF_PRESENTATION:
            require(key not in fields, f"duplicate DAMF presentation field {key}")
            fields[key] = value
            section = key
        elif section == "bedInstances" and (indent, item, key) == (6, True, "channels") and not value:
            continue
        elif section == "bedInstances" and (indent, item, key) == (10, True, "channel"):
            require(speaker is None, "missing DAMF bed ID")
            speaker = BED[value]
        elif (section, indent, item, key) in (("bedInstances", 12, False, "ID"), ("objects", 6, True, "ID")):
            track = ("object", int(value) - 10) if section == "objects" else ("bed", speaker)
            require(track[1] is not None and int(value) not in ids, "invalid DAMF element identity")
            ids[int(value)] = track
            tracks.append(track)
            speaker = None
        elif section == "trimMode" and indent == 6 and not item and not value and re.fullmatch(
                r"(No|Some|Many)Surrounds(No|Some|Many)Heights", key):
            require(key not in trims, f"duplicate DAMF trim configuration {key}")
            trim_name = key
            trims[key] = {}
        elif section == "trimMode" and indent == 8 and not item and key in DAMF_TRIM_FIELDS:
            require(trim_name is not None and key not in trims[trim_name], "invalid DAMF trim key")
            trims[trim_name][key] = value
        else:
            audit.diff("unknown-field", ["DAMF header", section], None, key)
    require(speaker is None, "incomplete DAMF bed")
    audit.check("header-version", None, "0.5.1", top.get("version"))
    audit.check("header-presentations", None, "", top.get("presentations"))
    for key, value in {"type": "home", "simplified": "false", "bedInstances": "", "objects": ""}.items():
        audit.check(f"header-{key}", None, value, fields.get(key))
    return fields, tracks, ids, trims


def damf_events(path):
    rows = key_values(path)
    first = next(rows, None)
    require(first is not None and first[:3] == (0, False, "sampleRate")
            and next(rows, None) == (0, False, "events", ""), "invalid DAMF metadata header")
    yield int(first[3])
    event = None
    for indent, item, key, value in rows:
        if item:
            require(indent == 2 and key == "ID", "invalid DAMF event start")
            if event is not None:
                yield event
            event = {"ID": value}
        else:
            require(event is not None and indent == 4 and key not in event, "invalid DAMF event field")
            event[key] = value
    if event is not None:
        yield event


def check_tracks(audit, expected, found):
    bed = [t[1] for t in expected if t[0] == "bed"]
    objects = [t for t in expected if t[0] == "object"]
    # Conformance may add the standard bed to coded bed channels as silence.
    conform = [t for t in BED.values() if t in (CONFORMED | set(bed))]
    choices = [[("bed", name) for name in order] + objects for order in (bed, conform)]
    if found not in choices:
        audit.diff("column-assignment", None, choices, found)
    for track in expected:
        if track[0] == "isf":
            audit.lose("isf-dropped", track)


def trim_fields(trim):
    if trim is None or trim["mode"] in (0, 3):
        return {}
    result = {}
    for index in range(9):
        raw = {"disabled": True} if trim["mode"] == 1 else trim["configs"][index]
        if raw.get("default"):
            continue
        fields = {"autoTrim": "false"} if raw["disabled"] else {}
        # TS 103 420 tables 35–37 and docs/oamd.md's measured code 14 rule.
        db = (6, 3, 1.5, 0.75, -0.75, -1.5, -3, -4.5, -6, -7.5, -9,
              -10.5, -12, -13.5, -15, -36)
        for source, target in (("centre_code", "centerTrim"), ("surround_code", "surroundTrim"),
                               ("height_code", "heightTrim")):
            if raw.get(source) is not None:
                fields[target] = Decimal(db[raw[source]])
        # TS 103 420 §§5.6.5.9–12: sign and 4-bit amount.
        for source, target in (("overhead_balance", "frontBackBalanceOverheadFloor"),
                               ("listener_balance", "frontBackBalanceListener")):
            if raw.get(source) is not None:
                positive, amount = raw[source]
                fields[target] = Decimal((1 if positive else -1) * (amount + 1)) / 16
        if fields:
            amounts = ("No", "Some", "Many")
            result[f"{amounts[index % 3]}Surrounds{amounts[index // 3]}Heights"] = fields
    return result


def check_trim(audit, trims, header_trim, warp, stream_trim=False):
    old_warp = old_trim = None
    for sample, trim in trims:
        if trim["warp"] != old_warp and trim["warp"] != warp:
            audit.lose("warp-mode-dropped", sample)
        old_warp = trim["warp"]
        mode = trim["mode"]
        if not stream_trim and mode != 2:
            # ADM and DAMF --trim-mode none only count mode-2 declarations.
            continue
        signature = (mode if mode in (1, 2) else 0, trim["configs"])
        if stream_trim:
            fields = trim_fields(trim)
            # A DAMF header describes one installed set. Report changes it
            # cannot carry, including a return to automatic trim.
            unrepresented = any(any(x is not None for x in c["reserved"]) or
                                (not c["default"] and not c["disabled"]
                                 and not any(c.get(k) is not None for k in (
                                     "centre_code", "surround_code", "height_code",
                                     "overhead_balance", "listener_balance")))
                                for c in trim["configs"])
            lost = fields != header_trim or unrepresented
        else:
            lost = True
        if signature != old_trim and lost:
            audit.lose("trim-config-dropped", sample)
        old_trim = signature


def damf_state(audit, at, expected, state):
    for key, source in (("active", "active"), ("snap", "snap"), ("elevation", "elevation"),
                        ("trimBypass", "bypass")):
        if source in expected:
            audit.check(source, at, str(expected[source]).lower(), state.get(key))
    for key, source in (("gain", "gain"), ("rampLength", "ramp")):
        audit.check(source, at, str(expected[source]), state.get(key))
    for key, source in (("importance", "importance"), ("size", "size"),
                        ("screenFactor", "screen"), ("depthFactor", "depth")):
        if source in expected:
            value = expected[source]
            if source == "size":
                # TS 103 420 table 17 and §5.6.1.2.3: width is code / 31.
                # docs/oamd.md describes the exported one-axis reduction.
                value = np.float32(value[0] / 31)
            raw = state.get(key)
            if raw is None:
                audit.diff(source, at, float(value), None)
            else:
                printed(audit, source, at, value, raw)
    if "pos" in expected:
        raw = state.get("pos", "")
        components = raw[1:-1].split(",") if raw.startswith("[") and raw.endswith("]") else []
        if len(components) != 3:
            audit.diff("position", at, expected["pos"], raw)
        else:
            for axis, value, text in zip("XYZ", expected["pos"], components):
                printed(audit, "position", [*at, axis], value, text.strip())
        zone = expected["zones"]
        audit.check("zone", at, ZONE_NAMES[zone if zone < 6 else 0], state.get("zones"))


def compare_damf(audit, path, config, events, trims, header, fps, stream_trim):
    fields, tracks, ids, written_trim = damf_header(audit, path)
    meta = path.with_suffix(".atmos.metadata")
    pcm = path.with_suffix(".atmos.audio")
    audit.check("metadata-link", None, meta.name, unquoted(fields.get("metadata", "")))
    audit.check("audio-link", None, pcm.name, unquoted(fields.get("audio", "")))
    audit.check("start", None, 0, float(decimal(fields["offset"])))
    if "ffoa" in fields:
        audit.check("ffoa", None, "00:00:00:00", fields["ffoa"])
    audit.check("damf-fps", None, fps, fields.get("fps"))
    raw_bed = [int(i) for i in re.findall(r"-?\d+", fields["scBedConfiguration"])]
    audit.check("damf-bed-ids", None, [BED_IDS[t[1]] for t in tracks if t[0] == "bed"], raw_bed)
    for track_id, track in ids.items():
        if track[0] == "bed":
            audit.check("bed-id", track, BED_IDS[track[1]], track_id)
    check_tracks(audit, config["columns"], tracks)
    trim = header[0] if header else None
    actual_trim = {name: {k: v if k == "autoTrim" else decimal(v) for k, v in values.items()}
                   for name, values in written_trim.items()}
    audit.check("trim", None, trim_fields(trim) if stream_trim else {}, actual_trim)
    warp = WARP.index(fields.get("warpMode", "warping"))
    if trim is None and "warpMode" in fields:
        audit.diff("warp-mode", None, None, fields["warpMode"])
    check_trim(audit, trims, actual_trim, warp, stream_trim)
    rows = damf_events(meta)
    audit.check("metadata-rate", None, config["rate"], next(rows))
    current = defaultdict(dict)
    last = {}
    for i, (expected, row) in enumerate(zip_longest(events, rows)):
        audit.events += 1
        if row is None:
            audit.diff("missing-event", i, expected[:2], None)
            continue
        track = ids.get(int(row.pop("ID")))
        sample = int(row.pop("samplePos"))
        if track is not None:
            bed = track[0] == "bed"
            options = {"headTrackMode": "undefined", "binauralRenderMode": "off" if bed else "undefined"}
            if not bed:
                options.update(dialog="-1", music="-1")
            at = [i, track, sample]
            field_names(audit, at, (BED_EVENT if bed else OBJECT_EVENT) | options.keys(), row)
            for key, value in options.items():
                if track not in current or key in row:
                    audit.check(key, at, value, row.get(key))
            current[track].update(row)
        if expected is None:
            audit.diff("extra-event", i, None, [track, sample])
            continue
        et, es, state = expected
        at = [i, et, es]
        audit.check("event-order", at, et, track)
        audit.check("event-time", at, es, sample)
        if et == track:
            damf_state(audit, at, state, current[track])
        if es < last.get(et, 0):
            audit.lose("out-of-order-written-as-is", [et, es])
        last[et] = es
    return caf(audit, pcm), tracks


def dbmd(audit, payload, tracks):
    # The measured dbmd fields are documented in docs/oamd.md and
    # docs/dolby-tools.md, The warp mode. The other payload bytes are opaque.
    require(len(payload) > 4, "short dbmd header")
    audit.check("dbmd-version", None, "06000001", payload[:4].hex())
    at = 4
    segments = {}
    while at < len(payload) and payload[at] != 0:
        tag, size = struct.unpack_from("<BH", payload, at)
        end = at + 3 + size
        require(end < len(payload) and tag not in segments, "invalid dbmd segment")
        segments[tag] = payload[at + 3:end]
        audit.check("dbmd-checksum", tag, 0, (sum(segments[tag]) + size + payload[end]) % 256)
        at = end + 1
    require(at == len(payload) - 1 and payload[at] == 0 and {7, 9, 10} <= segments.keys(),
            "incomplete dbmd segments")
    bed, flags = segments[9], segments[10]
    require(len(bed) >= 153 and len(flags) >= 142, "short dbmd bed or channel segment")
    mask = sum(1 << i for i, name in enumerate(BED.values()) if ("bed", name) in tracks)
    audit.check("dbmd-bed", None, mask, int.from_bytes(bed[135:137], "little"))
    audit.check("dbmd-channel-count", None, len(tracks), flags[4])
    audit.check("dbmd-channel-flags", None,
                [128 if t == ("bed", "LFE") else 132 for t in tracks],
                list(flags[142 + flags[4]:]))
    mode = bed[152]
    require(mode in range(128, 133), "unknown dbmd warp mode")
    return mode - 128 if mode != 132 else 1


def reference(node, tag):
    refs = node.findall(tag)
    require(len(refs) == 1 and refs[0].text, f"expected one {tag} on {node.tag}")
    return refs[0].text


def xml_fields(audit, at, node, attributes, children):
    field_names(audit, [at, node.tag, "attributes"], attributes, node.attrib)
    field_names(audit, [at, node.tag, "children"], children.keys(), (c.tag for c in node))
    for key, count in Counter(c.tag for c in node).items():
        if key in children and children[key] == 1 and count > 1:
            audit.diff("duplicate-field", [at, node.tag, key], 1, count)


def object_fields(audit, oid, obj):
    xml_fields(audit, oid, obj, {"audioObjectID", "audioObjectName", "start", "duration"},
               {"audioPackFormatIDRef": 1, "audioTrackUIDRef": None})
    for child in obj:
        xml_fields(audit, oid, child, set(), {})
    name = "Atmos_Bed_1" if oid == "AO_1001" else f"Atmos_Obj_{int(oid[3:], 16) - 0x100a}"
    audit.check("object-name", oid, name, obj.get("audioObjectName"))


BLOCK_LEAVES = {
    "speakerLabel": set(), "cartesian": set(), "position": {"coordinate"},
    "gain": {"gainUnit"}, "importance": set(), "width": set(), "depth": set(),
    "height": set(), "channelLock": set(), "jumpPosition": {"interpolationLength"},
}
ZONE_BOUNDS = {"minX", "maxX", "minY", "maxY", "minZ", "maxZ"}


def block_fields(audit, channel_id, blocks, bed):
    for i, block in enumerate(blocks, 1):
        at = [channel_id, i]
        audit.check("block-id", at, f"AB_{channel_id.removeprefix('AC_')}_{i:08x}",
                    block.get("audioBlockFormatID"))
        tags = {"speakerLabel", "cartesian", "position"} if bed else (
            BLOCK_LEAVES.keys() - {"speakerLabel"}) | {"zoneExclusion"}
        attributes = {"audioBlockFormatID"} if bed else {"audioBlockFormatID", "rtime", "duration"}
        xml_fields(audit, at, block, attributes, {tag: None if tag == "position" else 1 for tag in tags})
        for child in block:
            if child.tag == "zoneExclusion":
                xml_fields(audit, at, child, set(), {"zone": None})
                for zone in child:
                    xml_fields(audit, at, zone, ZONE_BOUNDS, {})
            elif child.tag in BLOCK_LEAVES:
                xml_fields(audit, at, child, BLOCK_LEAVES[child.tag], {})
                if child.tag == "position":
                    decimals = re.fullmatch(r"-?\d+\.\d{10}", child.text or "") is not None
                    audit.check("position-precision", at, True, decimals)


def adm_graph(audit, audio, chunks):
    # BS.2076 and EBU Tech 3285 §7: resolve each physical chna track through
    # the UID, track format, stream format, channel format, pack and owner.
    xml = ET.fromstring(read_chunk(audio, chunks, b"axml"))
    for node in xml.iter():
        node.tag = node.tag.rsplit("}", 1)[-1]
    extensions = list(xml.iter("audioFormatExtended"))
    require(extensions, "missing ADM audioFormatExtended")
    audit.check("adm-extension-count", None, 1, len(extensions))
    afe = extensions[0]
    graph = {}
    for tag in ("audioProgramme", "audioContent", "audioObject", "audioPackFormat",
                "audioTrackUID", "audioTrackFormat", "audioStreamFormat", "audioChannelFormat"):
        nodes = afe.findall(tag)
        key = "UID" if tag == "audioTrackUID" else tag + "ID"
        graph[tag] = {n.attrib[key]: n for n in nodes}
        require(len(graph[tag]) == len(nodes), f"duplicate {tag} ID")
    programme, = graph["audioProgramme"].values()
    content = graph["audioContent"][reference(programme, "audioContentIDRef")]
    dialogue = content.findall("dialogue")
    audit.check("content-dialogue", None, [("2", {"mixedContentKind": "0"})],
                [(node.text, node.attrib) for node in dialogue])
    owners = {}
    reachable = [p.text for p in content.findall("audioObjectIDRef")]
    require(len(set(reachable)) == len(reachable) and set(reachable) == graph["audioObject"].keys(),
            "ADM programme object references are incomplete or duplicated")
    for oid in reachable:
        obj = graph["audioObject"][oid]
        object_fields(audit, oid, obj)
        time_check(audit, "object-start", oid, 0, timecode(obj.attrib["start"]), audio.rate, 5)
        time_check(audit, "object-duration", oid, audio.frames, timecode(obj.attrib["duration"]), audio.rate, 5)
        for uid_ref in obj.findall("audioTrackUIDRef"):
            require(uid_ref.text not in owners, "ADM UID has multiple owners")
            owners[uid_ref.text] = (oid, obj)
    require(owners.keys() == graph["audioTrackUID"].keys(), "ADM owner and UID sets disagree")
    time_check(audit, "start", None, 0, timecode(programme.attrib["start"]), audio.rate, 5)
    time_check(audit, "end", None, audio.frames, timecode(programme.attrib["end"]), audio.rate, 5)
    chna = read_chunk(audio, chunks, b"chna")
    count, uids = struct.unpack_from("<HH", chna)
    require(len(chna) == 4 + uids * 40, "invalid chna length")
    audit.check("chna-count", None, [audio.channels, audio.channels], [count, uids])
    channels = {}
    seen = set()
    used = defaultdict(set)
    for number, uid, tf, pack, padding in struct.iter_unpack("<H12s14s11sB", chna[4:]):
        uid, tf, pack = (v.rstrip(b"\0").decode("ascii") for v in (uid, tf, pack))
        require(number not in channels and uid not in seen, "duplicate chna track or UID")
        audit.check("chna-padding", number, 0, padding)
        seen.add(uid)
        u = graph["audioTrackUID"][uid]
        audit.check("chna-track-ref", number, reference(u, "audioTrackFormatIDRef"), tf)
        audit.check("chna-pack-ref", number, reference(u, "audioPackFormatIDRef"), pack)
        audit.check("uid-rate", number, audio.rate, int(u.attrib["sampleRate"]))
        audit.check("uid-bit-depth", number, 24, int(u.attrib["bitDepth"]))
        oid, owner = owners[uid]
        audit.check("owner-pack", number, reference(owner, "audioPackFormatIDRef"), pack)
        track_format = graph["audioTrackFormat"][tf]
        stream_id = reference(track_format, "audioStreamFormatIDRef")
        stream = graph["audioStreamFormat"][stream_id]
        for node in (track_format, stream):
            audit.check("format-definition", [number, node.tag], "PCM", node.get("formatDefinition"))
            audit.check("format-label", [number, node.tag], "0001", node.get("formatLabel"))
        audit.check("stream-track-ref", number, tf, reference(stream, "audioTrackFormatIDRef"))
        audit.check("stream-pack-ref", number, pack, reference(stream, "audioPackFormatIDRef"))
        channel_id = reference(stream, "audioChannelFormatIDRef")
        pack_node = graph["audioPackFormat"][pack]
        require(channel_id in {r.text for r in pack_node.findall("audioChannelFormatIDRef")},
                "ADM pack does not contain its channel")
        channel = graph["audioChannelFormat"][channel_id]
        for tag, node_id in (("audioTrackFormat", tf), ("audioPackFormat", pack),
                             ("audioStreamFormat", stream_id), ("audioChannelFormat", channel_id)):
            used[tag].add(node_id)
        blocks = channel.findall("audioBlockFormat")
        bed = pack_node.attrib["typeDefinition"] == "DirectSpeakers"
        block_fields(audit, channel_id, blocks, bed)
        for node in (pack_node, channel):
            audit.check("type-label", [number, node.tag], "0001" if bed else "0003", node.get("typeLabel"))
        if bed:
            block, = blocks
            label = reference(block, "speakerLabel").removeprefix("RC_")
            track = ("bed", BED[label])
            audit.check("bed-owner", number, "AO_1001", oid)
            audit.check("bed-block-time", number, [None, None], [block.get("rtime"), block.get("duration")])
            audit.check("bed-cartesian", number, "1", block.findtext("cartesian"))
            coords = [(p.attrib["coordinate"], decimal(p.text)) for p in block.findall("position")]
            audit.check("bed-position", number, list(zip("XYZ", SPEAKER_POS[track[1]])), sorted(coords))
        else:
            audit.check("object-pack-type", number, "Objects", pack_node.attrib["typeDefinition"])
            track = ("object", int(oid.removeprefix("AO_"), 16) - 0x100b)
            audit.check("object-uid-count", oid, 1, len(owner.findall("audioTrackUIDRef")))
        audit.check("channel-type", number, pack_node.attrib["typeDefinition"], channel.attrib["typeDefinition"])
        channels[number] = (track, blocks)
    require(sorted(channels) == list(range(1, uids + 1)), "invalid chna track numbers")
    require(set(seen) == owners.keys(), "chna is missing an ADM track UID")
    for tag in ("audioTrackFormat", "audioPackFormat", "audioStreamFormat", "audioChannelFormat"):
        audit.check("adm-unreferenced", tag, sorted(used[tag]), sorted(graph[tag]))
    return [channels[i] for i in sorted(channels)]


def adm_signature(state, real):
    keys = ["active", "gain", "pos", "zones", "elevation", "snap"]
    return tuple(state[k] for k in keys) + (state["size"][0],) + ((state["ramp"],) if real else ())


def adm_project(audit, track, events, frames, real):
    deduped = {}
    for sample, state in sorted(events, key=lambda e: e[0]):
        if sample >= frames:
            audit.lose("event-beyond-end-dropped", [track, sample])
        else:
            if sample in deduped:
                audit.lose("same-position-superseded", [track, sample])
            deduped[sample] = state
    events = list(deduped.items())
    if not events or events[0][0] > 0:
        if events:
            audit.lose("late-first-event-held", [track, events[0][0]])
            state = events[0][1]
        else:
            state = dict(active=False, gain=0, pos=(0, 0, 0), size=(0, 0, 0),
                         zones=0, elevation=True, snap=False, ramp=0, importance=1,
                         bypass=False, screen=0, depth=0.25)
        if frames:
            events.insert(0, (0, state))
        minimum = 2
    else:
        minimum = 1
    # docs/audit/adm-remediation-plan.md: the last profile-invisible change
    # can be absorbed. Its lost fields still require ledger entries.
    keep = len(events)
    while keep > minimum and adm_signature(events[keep - 1][1], real) == adm_signature(events[keep - 2][1], real):
        keep -= 1
    for n, (sample, s) in enumerate(events):
        at = [track, sample]
        if s["active"] and s["importance"] != 1:
            audit.lose("importance-omitted", at)
        if s["screen"]:
            audit.lose("screen-reference-dropped", at)
        if s["bypass"]:
            audit.lose("trim-bypass-dropped", at)
        if not real and n and s["ramp"] != 250:
            # A trailing event without a block counts only its changed ramp.
            if n < keep or s["ramp"] != events[n - 1][1]["ramp"]:
                audit.lose("ramp-replaced", at)
                audit.ramp_sources[str(s["ramp"])] += 1
    return events[:keep]


# Profile tables 12 and 13, as evaluated in the ADM conformance matrix.
ZONE_RECTS = {
    "ZM1": "-1 1 -1 -.41934 -.499 .499",
    "ZM2L": "-1 -.75806 -.41934 .83871 -.499 .499",
    "ZM2R": ".75806 1 -.41934 .83871 -.499 .499",
    "ZM3L": "-1 -.16129 .5 1 -.499 .499",
    "ZM3Lss": "-1 -.51611 -.707 .49999 -.499 .499",
    "ZM3R": ".16129 1 .5 1 -.499 .499",
    "ZM3Rss": ".51611 1 -.707 .49999 -.499 .499",
    "ZM4": "-1 1 -1 .83871 -.499 .499",
    "ZM5": "-1 1 .5 1 -.499 .499",
    "ZB": "-1 1 -1 1 -1 -.4995",
    "ZT": "-1 1 -1 1 .4995 1",
}
ZONE_GROUPS = ("", "ZM1", "ZM2L ZM2R", "ZM3L ZM3Lss ZM3R ZM3Rss", "ZM4", "ZM5")


def adm_state(audit, at, block, state, interpolation, rate, real):
    audit.check("cartesian", at, "1", block.findtext("cartesian"))
    coords = {p.attrib["coordinate"]: p.text for p in block.findall("position")}
    axes = set(coords)
    if "Z" not in axes and state["pos"][2] == 0:
        coords["Z"] = "0"
    audit.check("position-axes", at, ["X", "Y", "Z"], sorted(coords))
    audit.check("position-count", at, len(axes), len(block.findall("position")))
    for axis, value in zip("XYZ", state["pos"]):
        if axis in coords:
            printed(audit, "position", [*at, axis], value, coords[axis], 10)
    gain = state["gain"]
    if not state["active"] or gain == "-inf":
        linear = 0.0
    else:
        # TS 103 420 table 18 and the BS.2076 linear-gain convention.
        linear = float(np.float32(10) ** np.float32(gain / 20))
    g = block.find("gain")
    if g is not None:
        audit.check("gain-unit", at, "linear", g.get("gainUnit", "linear"))
    printed(audit, "gain", at, linear, "1" if g is None else g.text, 10)
    audit.check("active", at, None if state["active"] else "0", block.findtext("importance"))
    # The ADM profile repeats the same TS 103 420 table 17 width on all axes.
    for tag in ("width", "depth", "height"):
        printed(audit, "size", [*at, tag], np.float32(state["size"][0] / 31),
                block.findtext(tag, "0"), 10)
    audit.check("snap", at, "1" if state["snap"] else "0", block.findtext("channelLock", "0"))
    jump = block.find("jumpPosition")
    audit.check("jumpPosition", at, "1", None if jump is None else jump.text)
    if jump is not None:
        time_check(audit, "ramp", at, interpolation, decimal(jump.attrib["interpolationLength"]),
                   rate, 10 if real else 6)
    names = ZONE_GROUPS[state["zones"] if state["zones"] < 6 else 0].split()
    if not state["elevation"]:
        names.extend(["ZB", "ZT"])
    zones = block.findall("zoneExclusion/zone")
    audit.check("zone", at, names, [z.text for z in zones])
    for z in zones:
        if z.text in ZONE_RECTS:
            bounds = [decimal(z.attrib[k]) for k in ("minX", "maxX", "minY", "maxY", "minZ", "maxZ")]
            audit.check("zone-bounds", at, list(map(decimal, ZONE_RECTS[z.text].split())), bounds)


def compare_adm(audit, path, config, events, trims, header, real):
    audio, chunks = bwf(path)
    if b"bext" in chunks:
        # EBU Tech 3285: timeReference is the unsigned sample start in bext.
        start, length = chunks[b"bext"]
        require(length >= 346, "short broadcast extension")
        with path.open("rb") as f:
            f.seek(start + 338)
            audit.check("bext-start", None, 0, unpack(f, "<Q")[0])
    channels = adm_graph(audit, audio, chunks)
    tracks = [t for t, _ in channels]
    check_tracks(audit, config["columns"], tracks)
    warp = dbmd(audit, read_chunk(audio, chunks, b"dbmd"), tracks)
    if (header is None or header[0] is None) and warp != 1:
        audit.diff("warp-mode", None, 1, warp)
    check_trim(audit, trims, {}, warp)
    if audio.rate != 48000:
        audit.lose("non-profile-sample-rate", 0)
    by_track = defaultdict(list)
    for track, sample, state in events:
        by_track[track].append((sample, state))
    for track, blocks in channels:
        source = by_track[track]
        if track[0] == "bed":
            if source:
                sample, state = source[0]
                for condition, name in (
                    (not state["active"] or state["gain"] != 0, "bed-gain-dropped"),
                    (state["active"] and state["importance"] != 1, "importance-omitted"),
                    (state["bypass"], "trim-bypass-dropped"),
                ):
                    if condition:
                        audit.lose(name, [track, sample])
                for sample, later in source[1:]:
                    if any(later[k] != state[k] for k in ("active", "gain", "importance", "bypass")):
                        audit.lose("bed-event-dropped", [track, sample])
                    state = later
            continue
        expected = adm_project(audit, track, source, config["frames"], real)
        for i, (event, block) in enumerate(zip_longest(expected, blocks)):
            audit.events += 1
            if event is None:
                audit.diff("extra-event", [track, i], None, block.get("rtime"))
                continue
            sample, state = event
            at = [track, i, sample]
            if block is None:
                audit.diff("missing-event", at, sample, None)
                continue
            stop = expected[i + 1][0] if i + 1 < len(expected) else config["frames"]
            start, duration = timecode(block.attrib["rtime"]), timecode(block.attrib["duration"])
            time_check(audit, "event-time", at, sample, start, audio.rate, 5)
            after = timecode(blocks[i + 1].attrib["rtime"]) if i + 1 < len(blocks) else None
            block_end(audit, at, start, duration, after, stop, audio.rate)
            interpolation = 0 if i == 0 else state["ramp"] if real else 250
            adm_state(audit, at, block, state, interpolation, audio.rate, real)
    return audio, tracks


def load_ledger(audit, path, target):
    if path is None:
        return {}, {}
    with path.open(encoding="utf-8") as f:
        ledger = json.load(f)
    require(isinstance(ledger, dict) and ledger.get("schema") == 2
            and ledger.get("target") == target, "wrong loss report schema or target")
    counts = {}
    for loss in ledger["losses"]:
        kind, count = loss["kind"], loss["count"]
        require(kind not in counts and type(count) is int and count > 0, "invalid loss report entry")
        counts[kind] = count
        audit.check("loss-class", kind, LOSS_CLASSES.get(kind), loss.get("class"))
        examples = loss.get("examples")
        if not isinstance(examples, list) or len(examples) > min(3, count):
            audit.diff("loss-examples", kind, "up to three observed sites", examples)
            continue
        for example in examples:
            site = (example["element"], example["sample"])
            if site not in audit.loss_sites.get(kind, ()):
                audit.diff("loss-example", kind, "an observed element and sample", example)
    declared = any(LOSS_CLASSES.get(kind) == "declared-loss" for kind in counts)
    audit.check("loss-declared-flag", None, declared, ledger.get("declared_loss"))
    ramps = ledger["ramp_sources"]
    require(isinstance(ramps, dict) and all(k.isdigit() and type(v) is int and v > 0
            for k, v in ramps.items()), "invalid loss report ramp histogram")
    return counts, ramps


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dump", type=Path, help="object_dump JSONL")
    parser.add_argument("pcm", help="object_dump interleaved i32le, or - for stdin")
    parser.add_argument("output", type=Path, help=".atmos header or ADM BWF")
    parser.add_argument("--loss-report", type=Path, help="writer's loss report JSON")
    parser.add_argument("--json", action="store_true", help="write machine-readable audit results")
    parser.add_argument("--all-events", action="store_true", help="writer used --all-events")
    parser.add_argument("--fps", choices=["23.976", "24", "25", "29.97", "30"], default="24",
                        help="expected DAMF presentation frame rate")
    parser.add_argument("--trim-mode", choices=["stream", "none"], default="stream",
                        help="DAMF writer's trim configuration setting")
    parser.add_argument("--adm-interpolation", choices=["profile", "real"], default="profile")
    args = parser.parse_args(argv)
    audit = Audit()
    target = "damf" if args.output.suffix.lower() == ".atmos" else "adm"
    try:
        config, events, trims, header = read_dump(args.dump, audit, args.all_events)
        if target == "damf":
            audio, tracks = compare_damf(audit, args.output, config, events, trims, header, args.fps,
                                         args.trim_mode == "stream")
        else:
            audio, tracks = compare_adm(audit, args.output, config, events, trims, header,
                                        args.adm_interpolation == "real")
        audit.check("pcm-rate", None, config["rate"], audio.rate)
        ledger, ramps = load_ledger(audit, args.loss_report, target)
        if args.loss_report is not None:
            for ramp in sorted(audit.ramp_sources.keys() | ramps.keys(), key=int):
                audit.check("ramp-loss-source", None, {ramp: audit.ramp_sources[ramp]}, {ramp: ramps.get(ramp, 0)})
        expected_bytes = config["frames"] * len(config["columns"]) * 4
        pcm = Path(args.pcm)
        if args.pcm != "-":
            require(pcm.stat().st_size == expected_bytes, "dump PCM size does not match JSONL")
        with (nullcontext(sys.stdin.buffer) if args.pcm == "-" else pcm.open("rb")) as file:
            compare_pcm(audit, file, audio, config["columns"], tracks, config["frames"])
            if args.pcm == "-":
                left = expected_bytes - audit.frames * len(config["columns"]) * 4
                while left:
                    chunk = file.read(min(left, 1 << 20))
                    require(chunk, "short PCM pipe")
                    left -= len(chunk)
                require(not file.read(1), "extra bytes in PCM pipe")
        summary = audit.report(ledger)
    except (OSError, ValueError, KeyError, TypeError, IndexError, OverflowError, struct.error,
            ET.ParseError, StopIteration, ArithmeticError) as error:
        if args.json:
            print(json.dumps({"error": str(error), "total": None, "source_errors": audit.source_errors}))
        else:
            print(f"Unreadable input: {error}", file=sys.stderr)
        return 2
    if args.json:
        print(json.dumps(summary, default=str))
    else:
        print(f"{summary['total']} differences across {audit.frames} PCM frames and {audit.events} events")
        print(f"Object reader reported {audit.source_errors} source errors")
        if audit.rounded_ends:
            print(f"{audit.rounded_ends} block ends are 10 us off the next start (no difference)")
        for diff in audit.differences:
            print("{kind} at {at}: expected {expected}, found {found}".format(**diff))
        for kind, count in sorted(ledger.items()):
            print(f"Declared loss {kind}: {count}")
    return int(bool(summary["total"]))


if __name__ == "__main__":
    sys.exit(main())

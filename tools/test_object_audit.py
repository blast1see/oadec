"""Known answers built directly in the three on-disk grammars."""

from contextlib import redirect_stdout
from decimal import Decimal
import io
import json
from pathlib import Path
import struct
import tempfile
from textwrap import dedent
import unittest

import object_audit


RATE = 48000
ROWS = [(100 + i, -400 - 2 * i) for i in range(12)]


def packed(rows, order):
    return b"".join(v.to_bytes(3, order, signed=True) for row in rows for v in row)


def chunk(name, data):
    return struct.pack("<4sI", name, len(data)) + data + bytes(len(data) % 2)


def dbmd_piece(tag, data):
    return struct.pack("<BH", tag, len(data)) + data + bytes([(-len(data) - sum(data)) % 256])


def adm_block(index, track, first, length, x, gain, ramp, jump=1):
    return (f'<audioBlockFormat audioBlockFormatID="AB_{0x31000 + track:08x}_{index:08x}" '
            f'rtime="00:00:00.{first:05d}" duration="00:00:00.{length:05d}">'
            f'<cartesian>1</cartesian><position coordinate="X">{x}</position>'
            f'<position coordinate="Y">0.0000000000</position>{gain}'
            f'<jumpPosition interpolationLength="{ramp}">{jump}</jumpPosition></audioBlockFormat>')


class AuditTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.atmos = self.root / "x.atmos"
        self.meta = self.root / "x.atmos.metadata"
        self.caf = self.root / "x.atmos.audio"
        self.wav = self.root / "x.wav"
        self.dump = self.root / "x.jsonl"
        self.pcm = self.root / "x.i32"
        self.ledger = self.root / "loss.json"
        self.make_dump()
        self.make_damf()
        self.make_adm()

    def make_dump(self):
        def record(base, first, second):
            body = dict(type="object", sample_offset=0, timing=[[0, 3]], reserved=None,
                        updates=[[first], [second]])
            payload = dict(elements=[dict(body=body, id=1, alternate=None, padding_zero=True)],
                           object_count=2, beds=[], dynamic=2, distribute=False,
                           reserved=[], padding_zero=True)
            return dict(event="oamd", base=base, first=base, unit=base, ordinal=0, offset=0,
                        size_ok=True, matched=2, payload=payload)

        left = [False, False, -1, 32, [0, 31, 0], 0, True, False, [0, 0, 0], None, None, [], False]
        right = [False, False, -1, 32, [62, 31, 0], 0, True, False, [0, 0, 0], None, None, [], False]
        centre = [False, False, 20, 32, [31, 31, 0], 0, True, False, [0, 0, 0], None, None, [], False]
        rows = [
            dict(event="opened", schema=1, codec="TrueHd", rate=RATE, section=0,
                 first=0, columns=[["object", 0], ["object", 1]]),
            record(0, left, right), dict(event="pcm", first=0, frames=4),
            record(4, centre, right), dict(event="pcm", first=4, frames=8),
            dict(event="end", frames=12, payloads=2, errors=0, stop=None),
        ]
        self.dump.write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")
        self.pcm.write_bytes(b"".join(struct.pack("<ii", *row) for row in ROWS))

    def make_damf(self):
        self.atmos.write_text(
            dedent("""\
                version: 0.5.1
                presentations:
                  - type: home
                    simplified: false
                    metadata: x.atmos.metadata
                    audio: x.atmos.audio
                    offset: 0.0
                    fps: 24
                    scBedConfiguration: []
                    bedInstances:
                    objects:
                      - ID: 10
                      - ID: 11
                """), encoding="utf-8")
        common = ("    active: true\n    snap: false\n    elevation: true\n    zones: all\n"
                  "    size: 0.0\n    importance: 1.0\n    gain: 0\n    rampLength: 3\n"
                  "    trimBypass: false\n    screenFactor: 0.0\n    depthFactor: 0.25\n"
                  "    dialog: -1\n    music: -1\n"
                  "    headTrackMode: undefined\n    binauralRenderMode: undefined\n")
        self.meta.write_text(
            dedent("""\
                sampleRate: 48000
                events:
                  - ID: 10
                    samplePos: 0
                    pos: [-1, 0, 0]
                """)
            + common + "  - ID: 11\n    samplePos: 0\n    pos: [1, 0, 0]\n"
            + common + "  - ID: 10\n    samplePos: 4\n    pos: [0, 0, 0]\n    gain: -6\n",
            encoding="utf-8")
        self.write_caf(ROWS)

    def write_caf(self, rows, order="big", size=None):
        audio = packed(rows, order)
        desc = struct.pack(">d4sIIIII", RATE, b"lpcm", 2 if order == "little" else 0, 6, 1, 2, 24)
        size = len(audio) + 4 if size is None else size
        self.caf.write_bytes(b"caff\0\1\0\0" + struct.pack(">4sq", b"desc", 32) + desc
                             + struct.pack(">4sqI", b"data", size, 0) + audio)

    def make_adm(self, swap=False, container=b"RF64", jump=1, transform=lambda xml: xml):
        audio = packed(ROWS, "little")
        fmt = struct.pack("<HHIIHH", 1, 2, RATE, RATE * 6, 6, 24)
        adm = ['<audioFormatExtended><audioProgramme audioProgrammeID="APR_1001" '
               'start="00:00:00.00000" end="00:00:00.00025"><audioContentIDRef>ACO_1001'
               '</audioContentIDRef></audioProgramme><audioContent audioContentID="ACO_1001">'
               '<audioObjectIDRef>AO_100b</audioObjectIDRef><audioObjectIDRef>AO_100c'
               '</audioObjectIDRef><dialogue mixedContentKind="0">2</dialogue></audioContent>']
        normal = ""
        reduced = "<gain>0.5011872053</gain>"
        entries = struct.pack("<HH", 2, 2)
        for i, blocks in enumerate([
            adm_block(1, 1, 0, 8, "-1.0000000000", normal, "0.000000")
            + adm_block(2, 1, 8, 17, "0.0000000000", reduced, "0.005208", jump),
            adm_block(1, 2, 0, 25, "1.0000000000", normal, "0.000000"),
        ], 1):
            obj = f"AO_{0x100a + i:04x}"
            uid = f"ATU_{i:08x}"
            pack = f"AP_{0x31000 + i:08x}"
            chan = f"AC_{0x31000 + i:08x}"
            stream = f"AS_{0x31000 + i:08x}"
            track = f"AT_{0x31000 + i:08x}_01"
            adm.append(
                f'<audioObject audioObjectID="{obj}" audioObjectName="Atmos_Obj_{i}" '
                f'start="00:00:00.00000" duration="00:00:00.00025">'
                f'<audioPackFormatIDRef>{pack}</audioPackFormatIDRef><audioTrackUIDRef>{uid}'
                f'</audioTrackUIDRef></audioObject><audioPackFormat audioPackFormatID="{pack}" '
                f'typeDefinition="Objects" typeLabel="0003"><audioChannelFormatIDRef>{chan}</audioChannelFormatIDRef>'
                f'</audioPackFormat><audioChannelFormat audioChannelFormatID="{chan}" '
                f'typeDefinition="Objects" typeLabel="0003">{blocks}</audioChannelFormat>'
                f'<audioStreamFormat audioStreamFormatID="{stream}" formatDefinition="PCM" formatLabel="0001">'
                f'<audioChannelFormatIDRef>{chan}'
                f'</audioChannelFormatIDRef><audioTrackFormatIDRef>{track}</audioTrackFormatIDRef>'
                f'<audioPackFormatIDRef>{pack}</audioPackFormatIDRef></audioStreamFormat>'
                f'<audioTrackFormat audioTrackFormatID="{track}" formatDefinition="PCM" formatLabel="0001">'
                f'<audioStreamFormatIDRef>{stream}'
                f'</audioStreamFormatIDRef></audioTrackFormat><audioTrackUID UID="{uid}" bitDepth="24" '
                f'sampleRate="48000"><audioTrackFormatIDRef>{track}</audioTrackFormatIDRef>'
                f'<audioPackFormatIDRef>{pack}</audioPackFormatIDRef></audioTrackUID>')
            entries += struct.pack("<H12s14s11sx", 3 - i if swap else i, uid.encode(),
                                   track.encode(), pack.encode())
        adm.append("</audioFormatExtended>")
        seg9 = bytearray(153)
        seg9[152] = 132
        seg10 = bytearray(146)
        seg10[4] = 2
        seg10[-2:] = bytes([132, 132])
        dbmd = b"\6\0\0\1" + dbmd_piece(7, b"") + dbmd_piece(9, seg9) + dbmd_piece(10, seg10) + b"\0"
        rest = (chunk(b"fmt ", fmt) + b"data\xff\xff\xff\xff" + audio
                + chunk(b"chna", entries) + chunk(b"dbmd", dbmd)
                + chunk(b"axml", transform("".join(adm)).encode()))
        ds64 = chunk(b"ds64", struct.pack("<QQQI", 4 + 36 + len(rest), len(audio), len(ROWS), 0))
        self.wav.write_bytes(container + b"\xff\xff\xff\xffWAVE" + ds64 + rest)
        self.ledger.write_text(json.dumps(dict(schema=2, target="adm", ramp_sources={"3": 1},
            declared_loss=False, losses=[{"kind": "ramp-replaced", "count": 1,
            "class": "profile-reduction", "examples": [{"element": 10, "sample": 4}]}])), encoding="utf-8")

    def audit(self, target, status=0, kind=None):
        out = io.StringIO()
        args = [str(self.dump), str(self.pcm), str(target), "--json"]
        if target == self.wav:
            args += ["--loss-report", str(self.ledger)]
        with redirect_stdout(out):
            actual = object_audit.main(args)
        result = json.loads(out.getvalue())
        self.assertEqual(actual, status, result)
        if kind:
            self.assertIn(kind, result["counts"], result)
        return result

    def damf_edit(self, old, new, kind):
        text = self.meta.read_text(encoding="utf-8")
        self.assertIn(old, text)
        self.meta.write_text(text.replace(old, new, 1), encoding="utf-8")
        self.audit(self.atmos, 1, kind)

    def test_intact_damf(self):
        self.assertEqual(self.audit(self.atmos)["events"], 3)

    def test_intact_rf64_and_bw64(self):
        self.assertEqual(self.audit(self.wav)["events"], 3)
        self.make_adm(container=b"BW64")
        self.audit(self.wav)

    def test_pcm_shift(self):
        self.write_caf([ROWS[-1], *ROWS[:-1]])
        self.audit(self.atmos, 1, "pcm")

    def test_pcm_bit(self):
        data = bytearray(self.caf.read_bytes())
        data[-1] ^= 1
        self.caf.write_bytes(data)
        self.assertEqual(self.audit(self.atmos, 1, "pcm")["counts"]["pcm"], 1)

    def test_pcm_swap(self):
        self.write_caf([(r, l) for l, r in ROWS])
        self.audit(self.atmos, 1, "pcm")

    def test_caf_that_was_never_closed(self):
        self.write_caf(ROWS, size=-1)
        # the samples are still compared
        self.assertEqual(self.audit(self.atmos, 1, "caf-open-size")["counts"], {"caf-open-size": 1})

    def test_little_endian_caf(self):
        self.write_caf(ROWS, order="little")
        self.assertEqual(self.audit(self.atmos, 1, "caf-endian")["counts"], {"caf-endian": 1})

    def test_event_deleted(self):
        self.damf_edit("  - ID: 10\n    samplePos: 4\n    pos: [0, 0, 0]\n    gain: -6\n", "", "missing-event")

    def test_event_one_sample_late(self):
        self.damf_edit("samplePos: 4", "samplePos: 5", "event-time")

    def test_position_final_digit(self):
        self.damf_edit("pos: [0, 0, 0]", "pos: [0.0000000001, 0, 0]", "position")

    def test_damf_final_digit_of_the_same_float32(self):
        for raw, count in (("0.73333335", 0), ("0.73333336", 1), ("0.73333334", 1)):
            audit = object_audit.Audit()
            object_audit.printed(audit, "position", 0, 11 / 15, raw)
            self.assertEqual(len(audit.differences), count, raw)

    def test_damf_coarse_number(self):
        self.damf_edit("depthFactor: 0.25", "depthFactor: 0.2", "depth")

    def test_unknown_damf_event_field(self):
        self.damf_edit("    active: true", "    active: true\n    unknown: 1", "unknown-field")

    def test_fixed_damf_event_field(self):
        self.damf_edit("dialog: -1", "dialog: 5", "dialog")

    def test_missing_damf_header_lines(self):
        for header in ("", "sampleRate: 48000\n"):
            with self.subTest(header=header):
                self.meta.write_text(header, encoding="utf-8")
                self.audit(self.atmos, 2)

    def test_quoted_names_in_the_header(self):
        header = self.atmos.read_text(encoding="utf-8")
        for quote in ("'x{}'", '"\\u0078{}"'):
            quoted = header
            for end in (".atmos.metadata", ".atmos.audio"):
                quoted = quoted.replace(f"x{end}", quote.format(end))
            self.assertNotEqual(quoted, header)
            self.atmos.write_text(quoted, encoding="utf-8")
            self.audit(self.atmos)
        self.assertEqual(object_audit.unquoted("'it''s #1'"), "it's #1")

    def test_nonobject_dump_record(self):
        rows = self.dump.read_text(encoding="utf-8").splitlines()
        for i in (0, 1):
            with self.subTest(i=i):
                altered = rows.copy()
                altered[i] = "[]"
                self.dump.write_text("\n".join(altered), encoding="utf-8")
                self.audit(self.atmos, 2)

    def test_findings_before_the_header(self):
        finding = json.dumps(dict(event="finding", finding="Crc")) + "\n"
        text = self.dump.read_text(encoding="utf-8")
        self.dump.write_text(finding * 2 + text, encoding="utf-8")
        self.audit(self.atmos)
        self.audit(self.wav)
        self.dump.write_text(finding, encoding="utf-8")
        self.audit(self.atmos, 2)

    def test_source_errors_and_stop(self):
        text = self.dump.read_text(encoding="utf-8").replace('"errors": 0', '"errors": 3')
        self.dump.write_text(text, encoding="utf-8")
        self.assertEqual(self.audit(self.atmos)["source_errors"], 3)
        self.dump.write_text(text.replace('"stop": null', '"stop": "input mapping changed"'),
                             encoding="utf-8")
        result = self.audit(self.atmos, 2)
        self.assertIn("object stream stopped before completion: input mapping changed", result["error"])
        self.assertEqual(result["source_errors"], 3)

    def test_gain_sign(self):
        self.damf_edit("gain: -6", "gain: 6", "gain")

    def test_ramp(self):
        self.damf_edit("rampLength: 3", "rampLength: 4", "ramp")

    def test_truncated_caf_and_bwf(self):
        for pcm, container in [(self.caf, self.atmos), (self.wav, self.wav)]:
            with self.subTest(pcm=pcm.name):
                pcm.write_bytes(pcm.read_bytes()[:-1])
                self.audit(container, 2)

    def test_chna_swap(self):
        self.make_adm(swap=True)
        self.audit(self.wav, 1, "column-assignment")

    def test_extra_event(self):
        with self.meta.open("a", encoding="utf-8") as f:
            f.write("  - ID: 10\n    samplePos: 6\n")
        self.audit(self.atmos, 1, "extra-event")

    def test_loss_line_removed(self):
        ledger = json.loads(self.ledger.read_text(encoding="utf-8"))
        ledger["losses"].clear()
        self.ledger.write_text(json.dumps(ledger), encoding="utf-8")
        self.audit(self.wav, 1, "unnamed-loss")

    def test_excess_and_inconsistent_loss_report(self):
        ledger = json.loads(self.ledger.read_text(encoding="utf-8"))
        ledger["losses"][0].update(count=2, examples=[{"element": 99, "sample": 1}])
        ledger["declared_loss"] = True
        ledger["ramp_sources"]["3"] = 2
        self.ledger.write_text(json.dumps(ledger), encoding="utf-8")
        result = self.audit(self.wav, 1, "excess-loss")
        self.assertTrue({"loss-example", "loss-declared-flag", "ramp-loss-source"} <= result["counts"].keys())

    def test_unreported_trailing_ramps(self):
        records = [json.loads(line) for line in self.dump.read_text(encoding="utf-8").splitlines()]
        extra = json.loads(json.dumps(records[3]))
        extra.update(base=5, first=5, unit=5)
        extra["payload"]["elements"][0]["body"]["timing"] = [[0, 6]]
        records.insert(4, extra)
        records[-1]["payloads"] = 3
        self.dump.write_text("".join(json.dumps(r) + "\n" for r in records), encoding="utf-8")
        result = self.audit(self.wav, 1, "unnamed-loss")
        self.assertEqual(result["counts"]["unnamed-loss"], 2)

    def test_jump_position(self):
        self.make_adm(jump=0)
        self.audit(self.wav, 1, "jumpPosition")

    def test_blocks_follow_each_other(self):
        first = 'rtime="00:00:00.00000" duration="00:00:00.00008"'
        last = 'rtime="00:00:00.00008" duration="00:00:00.00017"'
        self.assertEqual(self.audit(self.wav)["rounded_ends"], 0)
        # 4 samples are 83.3 us, 8 are 166.7 us
        for block, old, new in ((first, "00008", "00009"), (first, "00008", "00007"),
                                (last, "00017", "00018"), (last, "00017", "00016")):
            with self.subTest(block=block, new=new):
                self.make_adm(transform=lambda xml: xml.replace(
                    block, block[:-6] + new + '"', 1))
                result = self.audit(self.wav, 1)
                self.assertEqual(result["counts"], {"duration": 1})

    def test_the_two_ways_a_block_ends(self):
        # at 48 kHz: samples 2 (41.7 us) to 7 (145.8 us) and to 12, the end
        def ends(start, duration, after, at=2, stop=7):
            audit = object_audit.Audit()
            object_audit.block_end(audit, [0, 0, at], Decimal(start), Decimal(duration),
                                   after and Decimal(after), stop, RATE)
            return dict(audit.counts), audit.rounded_ends

        # what is left to the next start, and the 104.2 us rounded alone
        self.assertEqual(ends("0.00004", "0.00011", "0.00015"), ({}, 0))
        self.assertEqual(ends("0.00004", "0.00010", "0.00015"), ({}, 1))
        # one off that neither writer has, and two
        self.assertEqual(ends("0.00004", "0.00012", "0.00015"), ({"duration": 1}, 0))
        self.assertEqual(ends("0.00004", "0.00010", "0.00016"), ({"duration": 1}, 0))
        # the last block, against the end of the audio: 8 samples to 250 us
        self.assertEqual(ends("0.00008", "0.00017", None, 4, 12), ({}, 0))
        self.assertEqual(ends("0.00008", "0.00016", None, 4, 12), ({"duration": 1}, 0))
        # 2 to 9 samples: 187.5 us, and 145.8 us rounded alone ends at 190
        self.assertEqual(ends("0.00004", "0.00015", None, 2, 9), ({}, 0))
        # 5 to 13 samples: 104.2 to 270.8 us, 166.7 us alone ends at 270
        self.assertEqual(ends("0.00010", "0.00017", None, 5, 13), ({}, 0))
        # 2 to 7: 41.7 to 145.8 us, 104.2 us alone ends at 140 and not at 150
        self.assertEqual(ends("0.00004", "0.00010", None), ({}, 1))

    def test_adm_fields(self):
        for old, new, kind in (
            ("</gain>", "</gain><gain>1</gain>", "duplicate-field"),
            ("</jumpPosition>", "</jumpPosition><jumpPosition>0</jumpPosition>", "duplicate-field"),
            ("</audioObject>", "<mute>1</mute></audioObject>", "unknown-field"),
            ("<cartesian>", '<cartesian unknown="1">', "unknown-field"),
            ("AB_00031001_00000002", "AB_00031001_00000001", "block-id"),
        ):
            with self.subTest(new=new):
                self.make_adm(transform=lambda xml: xml.replace(old, new, 1))
                self.audit(self.wav, 1, kind)

    def test_trim_codes_and_balance(self):
        records = [json.loads(line) for line in self.dump.read_text(encoding="utf-8").splitlines()]
        default = dict(default=True, disabled=False, reserved=[None, None])
        first = dict(default, default=False, centre_code=14, overhead_balance=[False, 7])
        trim = dict(type="trim", warp=3, mode=2, reserved=0, bypass=None,
                    configs=[first, *[default] * 8])
        for record in records:
            if record["event"] == "oamd":
                record["payload"]["elements"].append(dict(
                    body=trim, id=2, alternate=None, padding_zero=True))
        self.dump.write_text("".join(json.dumps(r) + "\n" for r in records), encoding="utf-8")
        trim_header = "\n".join((
            "    warpMode: LoRo",
            "    trimMode:",
            "      NoSurroundsNoHeights:",
            "        centerTrim: -15",
            "        frontBackBalanceOverheadFloor: -0.5",
            "    bedInstances:",
        ))
        atmos = self.atmos.read_text(encoding="utf-8").replace("    bedInstances:", trim_header)
        self.atmos.write_text(atmos, encoding="utf-8")
        self.audit(self.atmos)
        self.atmos.write_text(atmos.replace("centerTrim: -15", "centerTrim: -16"), encoding="utf-8")
        self.audit(self.atmos, 1, "trim")

    def test_trim_counts_depend_on_the_header_setting(self):
        mode_one = dict(mode=1, warp=1, configs=[])
        default = dict(mode=0, warp=1, configs=[])
        updates = [(0, mode_one), (12, default)]
        audit = object_audit.Audit()
        object_audit.check_trim(audit, updates, {}, 1)
        self.assertFalse(audit.losses)
        audit = object_audit.Audit()
        header = object_audit.trim_fields(mode_one)
        object_audit.check_trim(audit, updates, header, 1, stream_trim=True)
        self.assertEqual(audit.losses, {"trim-config-dropped": 1})
        self.assertEqual(audit.loss_sites["trim-config-dropped"], {(0, 12)})

    def test_damf_origin(self):
        text = self.atmos.read_text(encoding="utf-8").replace(
            "    offset: 0.0\n", "    offset: 1.0\n    ffoa: 00:00:00:01\n")
        self.atmos.write_text(text, encoding="utf-8")
        result = self.audit(self.atmos, 1, "start")
        self.assertIn("ffoa", result["counts"])

    def test_truehd_double_rate_and_extended_position(self):
        records = [json.loads(line) for line in self.dump.read_text(encoding="utf-8").splitlines()]
        records[0]["rate"] = 96000
        records[1].update(offset=3, first=4)
        elements = records[1]["payload"]["elements"]
        elements[0]["body"].update(sample_offset=1, timing=[[1, 3]])
        elements.append(dict(id=5, alternate=None, padding_zero=True, body=dict(
            type="extended", precision=[[[1, 0, 0]], [[0, 0, 0]]], divergence=None, reserved=[])))
        self.dump.write_text("".join(json.dumps(r) + "\n" for r in records), encoding="utf-8")
        audit = object_audit.Audit()
        _, events, _, _ = object_audit.read_dump(self.dump, audit)
        self.assertFalse(audit.counts)
        self.assertEqual(events[0][1], 68)
        self.assertEqual(events[0][2]["ramp"], 6)
        self.assertAlmostEqual(events[0][2]["pos"][0], -1 + 2 / 310, places=7)

    def test_restatement_updates_the_ramp_without_an_event(self):
        rows = self.dump.read_text(encoding="utf-8").splitlines()
        restated = json.loads(rows[1])
        restated.update(base=2, first=2)
        restated["payload"]["elements"][0]["body"]["timing"] = [[0, 0]]
        timed = json.loads(json.dumps(restated))
        timed.update(base=4, first=4)
        timed["payload"]["elements"][0]["body"]["timing"] = [[1, 0]]
        rows[3:4] = [json.dumps(restated), json.dumps(timed)]
        rows[-1] = rows[-1].replace('"payloads": 2', '"payloads": 3')
        self.dump.write_text("\n".join(rows), encoding="utf-8")
        _, events, _, _ = object_audit.read_dump(self.dump, object_audit.Audit())
        self.assertEqual([sample for _, sample, _ in events], [0, 0])


if __name__ == "__main__":
    unittest.main()

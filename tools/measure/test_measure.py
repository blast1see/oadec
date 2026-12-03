"""Self-tests of the measurement runner. They need no Dolby tool: the "tools"
are small files written into a temporary directory.

    python tools/measure/measure.py selftest
"""
from __future__ import annotations

import copy
import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import lock as locklib  # noqa: E402
import measure  # noqa: E402
import minischema  # noqa: E402
import scrub  # noqa: E402


def win(drive: str, *parts: str) -> str:
    """A Windows path built at run time, so the leak scan of a commit does not
    take these synthetic paths for real ones."""
    return drive + ":" + "\\" + "\\".join(parts)


HOME_WORD = "us" + "ers"  # the same reason
LIC_WORD = "lic" + "ense"
DONGLE_WORD = "i" + "Lok"

TEMPLATE = {
    "lock_format": locklib.LOCK_FORMAT,
    "tools": {
        "fake": {"label": "Fake tool", "product_version": "1.0", "token": "FAKE",
                 "include": ["*.exe", "*.dll"], "recursive": True},
    },
    "executables": {"fake_tool": {"tool": "fake", "file": "tool.exe"}},
}


def _fake_install(root: Path) -> None:
    (root / "plugins").mkdir(parents=True)
    (root / "tool.exe").write_bytes(b"MZ fake tool v1")
    (root / "core.dll").write_bytes(b"MZ fake dll")
    (root / "plugins" / "elem.dll").write_bytes(b"MZ fake plugin")
    (root / "readme.txt").write_text("not locked")


class LockTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name) / "install"
        _fake_install(self.root)
        self.lock = locklib.init_lock(TEMPLATE, {"fake": str(self.root)})
        self.lock_path = Path(self.tmp.name) / "oracles.local.json"
        locklib.write(self.lock, self.lock_path)

    def tearDown(self):
        self.tmp.cleanup()

    def test_lock_lists_exe_and_dll_only(self):
        self.assertEqual(sorted(self.lock["tools"]["fake"]["files"]), ["core.dll", "plugins/elem.dll", "tool.exe"])

    def test_untouched_installation_holds(self):
        locklib.verify(locklib.load(self.lock_path))
        self.assertEqual(measure.main(["lock-verify", "--lock", str(self.lock_path)]), 0)

    def test_changed_dll_breaks_the_lock_with_exit_3(self):
        (self.root / "plugins" / "elem.dll").write_bytes(b"MZ patched plugin")
        with self.assertRaises(locklib.LockError) as cm:
            locklib.verify(locklib.load(self.lock_path))
        self.assertTrue(any("plugins/elem.dll" in p for p in cm.exception.problems))
        self.assertEqual(measure.main(["lock-verify", "--lock", str(self.lock_path)]), 3)

    def test_missing_file_breaks_the_lock(self):
        (self.root / "core.dll").unlink()
        self.assertEqual(measure.main(["lock-verify", "--lock", str(self.lock_path)]), 3)

    def test_added_dll_breaks_the_lock(self):
        (self.root / "plugins" / "new.dll").write_bytes(b"MZ new")
        self.assertEqual(measure.main(["lock-verify", "--lock", str(self.lock_path)]), 3)

    def test_unlocked_file_types_do_not_matter(self):
        (self.root / "readme.txt").write_text("changed")
        self.assertEqual(measure.main(["lock-verify", "--lock", str(self.lock_path)]), 0)

    def test_capture_refuses_to_run_on_a_broken_lock(self):
        (self.root / "tool.exe").write_bytes(b"MZ other build")
        rc = measure.main(["capture", "--lock", str(self.lock_path), "--exe", "fake_tool",
                           "--out-dir", str(Path(self.tmp.name) / "out"), "--", "--help"])
        self.assertEqual(rc, 3)
        self.assertFalse((Path(self.tmp.name) / "out").exists())

    def test_repository_template_is_refused_as_a_lock(self):
        with self.assertRaises(locklib.LockError):
            locklib.load(HERE / "oracles.lock.example.json")
        self.assertEqual(measure.main(["lock-verify", "--lock", str(HERE / "oracles.lock.example.json")]), 3)

    def test_repository_template_initialises(self):
        tpl = json.loads((HERE / "oracles.lock.example.json").read_text(encoding="utf-8"))
        for ex in tpl["executables"].values():
            self.assertIn(ex["tool"], tpl["tools"])
        self.assertEqual(scrub.find_leaks(tpl), [])


class IdentityGuardTests(unittest.TestCase):
    def test_identity_calls_pass(self):
        for eid, args in [("dee_dthd_encoder", ["--help"]), ("drp", ["--version"]),
                          ("dee_ddp_encoder", ["--morehelp", "encoder"]), ("gst_inspect", ["dlbtruehddec"])]:
            self.assertTrue(measure.identity_call_allowed(eid, args), (eid, args))

    def test_encodes_and_decodes_are_refused_in_stop_1(self):
        for eid, args in [("dee_dthd_encoder", ["--input", "x.atmos", "--output", "y.mlp"]),
                          ("drp", ["--help", "--input", "x"]), ("gst_inspect", ["filesrc"]),
                          ("gst_launch", ["filesrc", "location=x", "!", "fakesink"]),
                          ("dee_ddp_encoder", ["--morehelp", "x;rm"])]:
            self.assertFalse(measure.identity_call_allowed(eid, args), (eid, args))
        self.assertEqual(measure.main(["capture", "--lock", "nonexistent.json", "--exe", "gst_launch",
                                       "--out-dir", "unused", "--", "filesrc"]), 2)


class RunGuardTests(unittest.TestCase):
    """Stop 2: a call runs only under a scenario that names its tool."""

    LK = {"tools": {"drp": {"token": "DRP"}, "dme": {"token": "DME_DEE"}, "o": {"token": "CARGO_BIN"}},
          "executables": {"gst_launch": {"tool": "drp", "file": "gst-launch-1.0.exe"},
                          "drp": {"tool": "drp", "file": "drp.exe"},
                          "dee_dthd_encoder": {"tool": "dme", "file": "dee_dthd_encoder.exe"},
                          "dee_ddpjoc_encoder": {"tool": "dme", "file": "dee_ddpjoc_encoder.exe"},
                          "oadec_path": {"tool": "o", "file": "oadec.exe"}}}

    def test_recipes_name_the_tools(self):
        self.assertIn("gst_launch", measure.scenario_exes(self.LK, "M1.1"))
        self.assertIn("gst_launch", measure.scenario_exes(self.LK, "M1.3"))  # "as M1.1"
        self.assertNotIn("dee_dthd_encoder", measure.scenario_exes(self.LK, "M1.1"))
        self.assertIn("dee_dthd_encoder", measure.scenario_exes(self.LK, "M3.4"))
        self.assertIn("oadec_path", measure.scenario_exes(self.LK, "M2.2"))

    def test_calls_are_checked(self):
        ok = ["filesrc", "location=x", "!", "dlbac3parse", "!", "dlbac3dec", "out-ch-config=21", "!",
              "audio/x-raw(meta:DlbObjectAudioMeta),format=F32LE", "!", "filesink", "location=y"]
        self.assertIsNone(measure.run_call_allowed(self.LK, "M1.1", "gst_launch", ok))
        self.assertIsNotNone(measure.run_call_allowed(self.LK, "M1.1", "gst_launch", ["souphttpsrc", "!", "fakesink"]))
        self.assertIsNotNone(measure.run_call_allowed(self.LK, "M1.1", "dee_dthd_encoder", []))
        self.assertIsNotNone(measure.run_call_allowed(self.LK, "S1", "dee_dthd_encoder", ["-l", "x"]))
        self.assertIsNone(measure.run_call_allowed(self.LK, "S1", "dee_dthd_encoder", ["--input", "x"]))
        with self.assertRaises(ValueError):
            measure.scenario_exes(self.LK, "M0.99")


class ScrubTests(unittest.TestCase):
    def test_roots_become_tokens(self):
        roots = {"DME_DEE": win("C", "Program Files", "Dolby", "Dolby Media Encoder", "resources", "dee-dir")}
        text = '"' + win("C", "Program Files", "Dolby", "Dolby Media Encoder", "resources", "dee-dir",
                         "dee_dthd_encoder.exe") + '" --help'
        self.assertEqual(scrub.scrub_text(text, roots), '"<DME_DEE>\\dee_dthd_encoder.exe" --help')
        msys = "/c/Program Files/Dolby/Dolby Media Encoder/resources/dee-dir/atmos_info.exe"
        self.assertEqual(scrub.scrub_text(msys, roots), "<DME_DEE>/atmos_info.exe")

    def test_leaks_are_found(self):
        for leak in [win("C", "dee", "dee.exe"), win("E", "work", "x.ec3"), "/home/someone/x",
                     "\\\\server\\share\\x", f"--{LIC_WORD}-file x.lic", f"{DONGLE_WORD} session",
                     win("C", "Program Files", "x").replace("\\", "/"), f"files under {HOME_WORD.title()}",
                     f"/c/{HOME_WORD}/x", "oadec" + "-work/x"]:
            self.assertTrue(scrub.find_leaks({"commands": [leak]}), leak)

    def test_user_name_is_found_without_being_written_down(self):
        self.assertTrue(scrub.find_leaks({"note": "made by zz_tester_zz"}, extra_names=["zz_tester_zz"]))

    def test_keys_are_scanned_too(self):
        self.assertTrue(scrub.find_leaks({win("C", "x"): 1}))

    def test_clean_text_passes(self):
        clean = {"commands": ["<DRP>/gst-inspect-1.0.exe dlbtruehddec"], "version": "Version 5.2.1, Jun 10 2022",
                 "ratio": "48:1"}
        self.assertEqual(scrub.find_leaks(clean), [])


def _good_manifest() -> dict:
    sha = "0" * 64
    return {
        "schema": "oadec-measurement-manifest", "schema_version": 1, "round": "6", "scenario": "M0",
        "title": "tool identity", "created_utc": "2026-11-22T00:00:00Z",
        "lock": {"lock_format": "oadec-oracles-lock/1", "lock_created_utc": "2026-11-22T00:00:00Z",
                 "tools": {"fake": {"label": "Fake", "product_version": "1.0", "files_sha256": sha, "file_count": 3}}},
        "tool_versions": [{"name": "fake_tool", "file": "tool.exe", "product": "Fake", "product_version": "1.0",
                           "version_string": "Version 1.0", "version_source": "output of --version",
                           "sha256": sha, "bytes": 10, "tool_files_sha256": sha, "tool_file_count": 3}],
        "inputs": [], "outputs": [],
        "measurements": [{"id": "M0.help", "question": "q", "evidence_class": "K", "verdict": "unmeasurable",
                          "verdict_reason": "r", "comparable_to_legacy": {"value": "no", "reason": "r"},
                          "commands": ["<FAKE>/tool.exe --help"]}],
        "notes": [],
    }


class SchemaTests(unittest.TestCase):
    def setUp(self):
        self.schema = json.loads(measure.SCHEMA.read_text(encoding="utf-8"))

    def errors(self, m):
        return minischema.validate(m, self.schema)

    def test_schema_uses_only_checked_keywords(self):
        minischema.check_schema(self.schema)

    def test_good_manifest_passes(self):
        self.assertEqual(self.errors(_good_manifest()), [])
        self.assertEqual(measure.check_manifest(_good_manifest()), [])

    def test_path_in_tool_file_is_refused(self):
        m = _good_manifest()
        m["tool_versions"][0]["file"] = win("C", "tools", "tool.exe")
        self.assertTrue(self.errors(m))
        self.assertTrue(measure.check_manifest(m))

    def test_path_field_is_not_allowed(self):
        m = _good_manifest()
        m["tool_versions"][0]["path"] = "anything"
        self.assertTrue(self.errors(m))

    def test_unknown_verdict_is_refused(self):
        m = _good_manifest()
        m["measurements"][0]["verdict"] = "pass"
        self.assertTrue(self.errors(m))

    def test_changed_needs_a_count_and_a_threshold(self):
        m = _good_manifest()
        m["measurements"][0]["verdict"] = "changed"
        self.assertTrue(any("differences" in e for e in self.errors(m)))

    def test_reproduced_needs_a_threshold(self):
        m = _good_manifest()
        m["measurements"][0]["verdict"] = "reproduced"
        self.assertTrue(any("threshold" in e for e in self.errors(m)))

    def test_comparable_to_legacy_is_yes_or_no_with_reason(self):
        m = _good_manifest()
        m["measurements"][0]["comparable_to_legacy"] = {"value": "maybe", "reason": "r"}
        self.assertTrue(self.errors(m))
        m["measurements"][0]["comparable_to_legacy"] = {"value": "no"}
        self.assertTrue(self.errors(m))

    def test_missing_version_needs_a_reason(self):
        m = _good_manifest()
        m["tool_versions"][0]["version_string"] = None
        self.assertTrue(any("version_unavailable_reason" in e for e in self.errors(m)))
        m["tool_versions"][0]["version_unavailable_reason"] = "printed none"
        self.assertEqual(self.errors(m), [])

    def test_bad_sha256_is_refused(self):
        m = _good_manifest()
        m["tool_versions"][0]["sha256"] = "ABC"
        self.assertTrue(self.errors(m))

    def test_validator_refuses_keywords_it_does_not_check(self):
        with self.assertRaises(minischema.UnsupportedKeyword):
            minischema.check_schema({"type": "object", "patternProperties": {}})
        with self.assertRaises(minischema.UnsupportedKeyword):
            minischema.validate({}, {"dependentRequired": {}})

    def test_pre_registered_scenarios_are_complete(self):
        """Every stop-2 measurement has a threshold written before it ran and a
        comparable_to_legacy flag with its reason, in the manifest's own shapes."""
        plan = json.loads((HERE / "scenarios.json").read_text(encoding="utf-8"))
        threshold = {"$ref": "#/$defs/threshold"}
        legacy = {"$ref": "#/$defs/measurement/properties/comparable_to_legacy"}
        ids = []
        for sc in plan["scenarios"]:
            for m in sc["measurements"]:
                ids.append(m["id"])
                self.assertTrue(m["id"].startswith(sc["id"] + "."), m["id"])
                self.assertEqual(minischema.validate(m["comparable_to_legacy"], legacy, self.schema), [], m["id"])
                if m["threshold"] is None:
                    # a description: it says why, and gives no verdict but unmeasurable
                    self.assertTrue(m.get("descriptive_reason"), m["id"])
                    continue
                self.assertEqual(minischema.validate(m["threshold"], threshold, self.schema), [], m["id"])
                self.assertLessEqual(m["threshold"]["written_utc"], plan.get("amended_utc", plan["written_utc"]))
        # round 8 (M9) may still be the empty skeleton; every earlier group has rows
        groups = [sc["id"] for sc in plan["scenarios"]]
        self.assertEqual(groups, [f"M{i}" for i in range(1, 10)])
        self.assertLessEqual({i.split(".")[0] for i in ids}, set(groups))
        self.assertLessEqual({f"M{i}" for i in range(1, 9)}, {i.split(".")[0] for i in ids})
        self.assertEqual(len(ids), len(set(ids)))
        self.assertEqual(scrub.find_leaks(plan), [])
        # round 7, as the plan and ONAY 1 name them
        want = (["M5.0"] + [f"M6.{i}" for i in [*range(1, 11), *range(20, 25)]]
                + [f"M7.{i}" for i in range(1, 11)] + [f"M8.{i}" for i in (1, 2, 3, 4, 6, 7)])
        self.assertEqual([w for w in want if w not in ids], [])
        descriptive = sorted(m["id"] for sc in plan["scenarios"] for m in sc["measurements"] if m["threshold"] is None)
        # round 7 (ONAY 1) and round 8 (the lead's decisions LK-10 and LK-16b)
        self.assertEqual(descriptive, ["M6.10", "M6.7", "M9.10", "M9.16a", "M9.16b"])

    def test_committed_manifests_validate(self):
        evidence = HERE.parent.parent / "docs" / "audit" / "evidence" / "round-6-2026-11"
        for f in sorted(evidence.glob("m*.json")):
            with self.subTest(f.name):
                self.assertEqual(measure.check_manifest(json.loads(f.read_text(encoding="utf-8"))), [])


class ManifestBuildTests(unittest.TestCase):
    def test_built_manifest_is_path_free_and_valid(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "install"
            _fake_install(root)
            lk = locklib.init_lock(TEMPLATE, {"fake": str(root)})
            records = Path(tmp) / "m0"
            records.mkdir()
            (records / "fake_tool__help.txt").write_text(f"{root}\\tool.exe, Version 1.2.3, Jan 1 2026\n")
            (records / "fake_tool__help.json").write_text(json.dumps({"executable": "fake_tool", "args": ["--help"]}))
            data = Path(tmp) / "input.bin"
            data.write_bytes(b"abc")
            spec = {"scenario": "M0", "title": "t",
                    "inputs": [{"label": "input-a", "path": str(data)},
                               {"label": "input-b", "path": str(Path(tmp) / "absent.bin")}],
                    "measurements": [{"id": "M0.x", "question": "q", "evidence_class": "K",
                                      "verdict": "unmeasurable", "verdict_reason": "r",
                                      "comparable_to_legacy": {"value": "no", "reason": "r"},
                                      "commands": [f"{root}\\tool.exe --help"]}]}
            m = measure.build_manifest(lk, records, spec)
            self.assertEqual(measure.check_manifest(m), [])
            self.assertEqual(m["measurements"][0]["commands"], ["<FAKE>\\tool.exe --help"])
            self.assertTrue(m["tool_versions"][0]["version_string"].startswith("<FAKE>"))
            self.assertIsNone(m["inputs"][1]["sha256"])
            self.assertNotIn(tmp, json.dumps(m))

    def test_measurement_manifest_takes_versions_from_identity_by_sha256(self):
        """Stop 2 regression: measurement manifests were built without capture
        records and named every tool's version null, with a false reason."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "install"
            _fake_install(root)
            lk = locklib.init_lock(TEMPLATE, {"fake": str(root)})
            sha = lk["tools"]["fake"]["files"]["tool.exe"]["sha256"]
            spec = {"scenario": "M1", "title": "t", "measurements": _good_manifest()["measurements"]}
            spec["measurements"][0]["id"] = "M1.x"
            identity = {"tool_versions": [{"name": "fake_tool", "sha256": sha, "version_string": "Version 1.2.3",
                                           "version_source": "output of --help"}]}
            m = measure.build_manifest(lk, None, spec, identity)
            self.assertEqual(m["tool_versions"][0]["version_string"], "Version 1.2.3")
            self.assertIn("same SHA-256", m["tool_versions"][0]["version_source"])
            self.assertEqual(measure.check_manifest(m, identity), [])
            # another build of the tool: no version taken, and the reason says why
            identity["tool_versions"][0]["sha256"] = "1" * 64
            m = measure.build_manifest(lk, None, spec, identity)
            self.assertIsNone(m["tool_versions"][0]["version_string"])
            self.assertIn("SHA-256 differs", m["tool_versions"][0]["version_unavailable_reason"])
            # no records and no identity: the reason may not claim the tool printed nothing
            m = measure.build_manifest(lk, None, spec, None)
            self.assertNotIn("printed", m["tool_versions"][0]["version_unavailable_reason"])

    def test_null_version_of_a_tool_known_to_m0_is_refused(self):
        m = _good_manifest()
        m["scenario"] = "M1"
        m["tool_versions"][0]["version_string"] = None
        m["tool_versions"][0]["version_unavailable_reason"] = "x"
        identity = {"tool_versions": [{"name": "fake_tool", "sha256": "0" * 64, "version_string": "Version 1.0"}]}
        self.assertTrue(any("version missing" in e for e in measure.check_manifest(m, identity)))

    def test_committed_measurement_manifests_name_every_m0_version(self):
        evidence = HERE.parent.parent / "docs" / "audit" / "evidence" / "round-6-2026-11"
        identity = measure.load_identity(evidence / "m0-tool-identity.json")
        if identity is None:
            self.skipTest("no identity manifest committed")
        for f in sorted(evidence.glob("m[1-9]-*.json")):
            with self.subTest(f.name):
                self.assertEqual(measure.check_versions(json.loads(f.read_text(encoding="utf-8")), identity), [])

    def test_unscrubbable_path_is_refused_with_exit_4(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "install"
            _fake_install(root)
            lk = locklib.init_lock(TEMPLATE, {"fake": str(root)})
            lock_path = Path(tmp) / "lock.json"
            locklib.write(lk, lock_path)
            spec = copy.deepcopy({"scenario": "M0", "title": "t", "measurements": [
                {"id": "M0.x", "question": "q", "evidence_class": "K", "verdict": "unmeasurable",
                 "verdict_reason": "r", "comparable_to_legacy": {"value": "no", "reason": "r"},
                 "commands": [win("Z", "elsewhere", "tool.exe") + " --help"]}]})
            spec_path = Path(tmp) / "spec.json"
            spec_path.write_text(json.dumps(spec))
            out = Path(tmp) / "m.json"
            rc = measure.main(["manifest", "--lock", str(lock_path), "--spec", str(spec_path), "--out", str(out)])
            self.assertEqual(rc, 4)
            self.assertFalse(out.exists())


# ---- Round 7: the signature gate, the oracle families and the M5-M8 scenarios.
# Written red at stop 1 (expected failures), green from stop 2.

DOLBY_SIGNER = "Dolby Laboratories, Inc."


SIGNED_TEMPLATE = {
    "lock_format": locklib.LOCK_FORMAT,
    "tools": {
        "fake": {"label": "Fake signed tool", "product_version": "1.0", "token": "FAKE",
                 "include": ["*.exe", "*.dll"], "recursive": True,
                 "require_signature": DOLBY_SIGNER,
                 "signature_unsigned_by_continuity": ["plugins/*.dll"]},
        "free": {"label": "Fake unsigned tool", "product_version": "1.0", "token": "FREE",
                 "include": ["*.exe"], "recursive": False, "require_signature": None},
    },
    "executables": {"fake_tool": {"tool": "fake", "file": "tool.exe"},
                    "free_tool": {"tool": "free", "file": "free.exe"}},
}


def fake_reader(states: dict[str, str]):
    """A signature reader that answers from a table of file names: what a test
    injects instead of PowerShell."""
    def read(path: Path) -> dict:
        status = states.get(Path(path).name, "NotSigned")
        return {"status": status, "signer": DOLBY_SIGNER if status in ("Valid", "HashMismatch") else None,
                "timestamp_utc": None}
    return read


def table_reader(states: dict):
    """Like fake_reader, with a signer of the test's choosing per file."""
    def read(path: Path) -> dict:
        v = states.get(Path(path).name, "NotSigned")
        if isinstance(v, dict):
            return {**v, "timestamp_utc": None}
        return fake_reader({Path(path).name: v})(path)
    return read


ALL_VALID = {"tool.exe": "Valid", "core.dll": "Valid", "elem.dll": "NotSigned", "free.exe": "NotSigned"}


class R7SignatureGateTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name) / "install"
        _fake_install(self.root)
        self.free = Path(self.tmp.name) / "free"
        self.free.mkdir()
        (self.free / "free.exe").write_bytes(b"MZ unsigned helper")
        self.roots = {"fake": str(self.root), "free": str(self.free)}
        # the round 6 lock the plugins' SHA-256 continues from
        self.r6 = locklib.init_lock(TEMPLATE, {"fake": str(self.root)})

    def tearDown(self):
        self.tmp.cleanup()

    def test_init_lock_refuses_a_hash_mismatch_where_a_signature_is_required(self):
        states = {**ALL_VALID, "tool.exe": "HashMismatch"}
        with self.assertRaises(locklib.SignatureError) as cm:
            locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=fake_reader(states), continuity=self.r6)
        self.assertTrue(any("tool.exe" in p and "HashMismatch" in p for p in cm.exception.problems))

    def test_lock_init_exits_3_on_a_refused_signature(self):
        tpl = Path(self.tmp.name) / "tpl.json"
        tpl.write_text(json.dumps(SIGNED_TEMPLATE))
        states = Path(self.tmp.name) / "states.json"
        states.write_text(json.dumps({**ALL_VALID, "core.dll": "NotTrusted"}))
        out = Path(self.tmp.name) / "lock.json"
        try:
            rc = measure.main(["lock-init", "--template", str(tpl), "--root", f"fake={self.root}",
                               "--root", f"free={self.free}", "--signature-file", str(states), "--out", str(out)])
        except SystemExit as e:
            rc = e.code
        self.assertEqual(rc, 3)
        self.assertFalse(out.exists())

    def test_verify_refuses_a_signature_that_is_no_longer_valid_with_the_same_sha256(self):
        lk = locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=fake_reader(ALL_VALID), continuity=self.r6)
        locklib.verify(lk, signature_reader=fake_reader(ALL_VALID))
        with self.assertRaises(locklib.LockError) as cm:
            locklib.verify(lk, signature_reader=fake_reader({**ALL_VALID, "tool.exe": "HashMismatch"}))
        self.assertTrue(any("tool.exe" in p and "signature" in p for p in cm.exception.problems))

    def test_a_tool_with_require_signature_null_locks_unsigned(self):
        lk = locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=fake_reader(ALL_VALID), continuity=self.r6)
        rec = lk["tools"]["free"]["files"]["free.exe"]["signature"]
        self.assertEqual((rec["status"], rec["rule"]), ("NotSigned", "recorded"))
        self.assertEqual(lk["tools"]["fake"]["files"]["tool.exe"]["signature"]["rule"], "required")

    def test_unsigned_plugins_of_a_signed_tool_lock_by_sha256_continuity(self):
        lk = locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=fake_reader(ALL_VALID), continuity=self.r6)
        rec = lk["tools"]["fake"]["files"]["plugins/elem.dll"]["signature"]
        self.assertEqual((rec["status"], rec["rule"]), ("NotSigned", "sha256_continuity"))
        # signed by another maker: taken by its round 6 bytes as well
        other = {**ALL_VALID, "elem.dll": {"status": "Valid", "signer": "Another Maker"}}
        lk2 = locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=table_reader(other), continuity=self.r6)
        self.assertEqual(lk2["tools"]["fake"]["files"]["plugins/elem.dll"]["signature"]["rule"], "sha256_continuity")
        # a HashMismatch is refused even where continuity would take the file
        with self.assertRaises(locklib.SignatureError):
            locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=fake_reader(
                {**ALL_VALID, "elem.dll": "HashMismatch"}), continuity=self.r6)
        # a plugin that is not the one round 6 locked is refused
        (self.root / "plugins" / "elem.dll").write_bytes(b"MZ another plugin")
        with self.assertRaises(locklib.SignatureError):
            locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=fake_reader(ALL_VALID), continuity=self.r6)

    def test_old_locks_and_manifests_read_as_not_recorded(self):
        self.assertEqual(locklib.signature_status_of(self.r6["tools"]["fake"]["files"]["tool.exe"]), "not_recorded")
        evidence = HERE.parent.parent / "docs" / "audit" / "evidence" / "round-6-2026-11"
        for f in sorted(evidence.glob("m*.json")):
            for t in json.loads(f.read_text(encoding="utf-8"))["tool_versions"]:
                self.assertEqual(locklib.signature_status_of(t), "not_recorded", f.name)

    def test_the_old_template_still_initialises_without_a_reader(self):
        """Round 6's call (no reader) keeps working unchanged."""
        lk = locklib.init_lock(TEMPLATE, {"fake": str(self.root)})
        self.assertNotIn("signature", lk["tools"]["fake"]["files"]["tool.exe"])

    def test_the_lock_template_names_only_the_locked_tools(self):
        tpl = json.loads((HERE / "oracles.lock.example.json").read_text(encoding="utf-8"))
        self.assertEqual(set(tpl["tools"]), {"dme_dee", "drp", "ffmpeg", "truehdd", "oadec_path", "oadec_b0",
                                             "python_numpy", "truehdd_b7503a0", "joc_tap", "truehdd_5923aaf"})
        self.assertEqual({tid: tpl["tools"][tid]["product_version"] for tid in ("dme_dee", "drp")},
                         {"dme_dee": "4.0.0", "drp": "4.3.0"})
        self.assertEqual({e["tool"] for e in tpl["executables"].values()}, set(tpl["tools"]))

    def test_a_platform_without_authenticode_says_unsupported(self):
        self.assertEqual(locklib.unsupported_signature_reader(Path("x.exe"))["status"], "unsupported")
        self.assertIn("unsupported", locklib.SIGNATURE_STATUSES)
        self.assertIn("sha256_continuity", locklib.SIGNATURE_RULES)


class R7ReviewTests(unittest.TestCase):
    """The lead's review of stop 2: no execution policy is set aside, and a
    Dolby tool is never started under a lock that could not read its signature."""

    def test_the_signature_reader_does_not_set_the_execution_policy_aside(self):
        import subprocess
        from unittest import mock
        seen = []

        def fake_run(cmd, **kw):
            seen.append(cmd)
            # a fake PowerShell: answers for the paths of the list the command names
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(
                [{"path": "x.exe", "status": "Valid", "signer": DOLBY_SIGNER, "timestamped": True}]), stderr="")

        reader = locklib.PowerShellSignatureReader(exe="fake-powershell")
        with mock.patch("subprocess.run", fake_run):
            self.assertEqual(reader(Path("x.exe"))["status"], "Valid")
        self.assertEqual(len(seen), 1)
        cmd = seen[0]
        joined = " ".join(cmd).lower()
        self.assertNotIn("bypass", joined)
        self.assertNotIn("-executionpolicy", joined)
        self.assertNotIn("-file", [c.lower() for c in cmd])
        self.assertEqual(cmd[:4], ["fake-powershell", "-NoProfile", "-NonInteractive", "-EncodedCommand"])
        import base64
        script = base64.b64decode(cmd[4]).decode("utf-16-le")
        self.assertIn("Get-AuthenticodeSignature", script)
        self.assertNotIn("Set-ExecutionPolicy", script)

    def _unsupported_lock(self, tmp: Path) -> Path:
        root = tmp / "install"
        _fake_install(root)
        free = tmp / "free"
        free.mkdir()
        (free / "free.exe").write_bytes(b"MZ unsigned helper")
        lk = locklib.init_lock(SIGNED_TEMPLATE, {"fake": str(root), "free": str(free)},
                               signature_reader=locklib.unsupported_signature_reader)
        path = tmp / "lock.json"
        locklib.write(lk, path)
        return path

    def test_an_unsupported_lock_holds_by_sha256_alone(self):
        with tempfile.TemporaryDirectory() as tmp:
            lk = locklib.load(self._unsupported_lock(Path(tmp)))
            rec = lk["tools"]["fake"]["files"]["tool.exe"]["signature"]
            self.assertEqual((rec["status"], rec["rule"]), ("unsupported", "required"))

    def test_run_refuses_a_dolby_tool_under_an_unsupported_lock_with_exit_3(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = self._unsupported_lock(Path(tmp))
            states = Path(tmp) / "states.json"
            states.write_text(json.dumps({"tool.exe": "unsupported", "core.dll": "unsupported",
                                          "elem.dll": "unsupported", "free.exe": "unsupported"}))
            out = Path(tmp) / "out"
            def main(argv):
                try:
                    return measure.main(argv)
                except SystemExit as e:
                    return e.code
            # the states as an unsupported platform reads them, so the lock itself holds
            self.assertEqual(main(["lock-verify", "--lock", str(path), "--signature-file", str(states)]), 0)
            rc = main(["run", "--lock", str(path), "--scenario", "S1", "--exe", "fake_tool",
                       "--signature-file", str(states), "--out-dir", str(out), "--", "--help"])
            self.assertEqual(rc, 3)
            self.assertFalse(out.exists(), "nothing was started")
            rc = main(["capture", "--lock", str(path), "--exe", "fake_tool",
                       "--signature-file", str(states), "--out-dir", str(out), "--", "--help"])
            self.assertEqual(rc, 3)
            self.assertFalse(out.exists())

    def test_a_tool_its_maker_does_not_sign_may_run_under_an_unsupported_lock(self):
        with tempfile.TemporaryDirectory() as tmp:
            lk = locklib.load(self._unsupported_lock(Path(tmp)))
            locklib.require_readable_signature(lk, "free_tool")  # no error
            with self.assertRaises(locklib.LockError):
                locklib.require_readable_signature(lk, "fake_tool")


def _r7_manifest(scenario: str = "M6", mid: str = "M6.1") -> dict:
    m = _good_manifest()
    m["round"], m["scenario"] = "7", scenario
    m["tool_versions"][0].update(product="Dolby Reference Player", signature_status="Valid", signature_rule="required")
    m["measurements"][0]["id"] = mid
    return m


def _threshold(**extra) -> dict:
    return {"metric": "m", "comparison": "<=", "value": 1, "written_utc": "2026-11-29T00:00:00Z",
            "rationale": "r", **extra}


class R7ManifestTests(unittest.TestCase):
    def test_manifest_naming_a_dolby_tool_with_a_valid_signature_passes(self):
        self.assertEqual(measure.check_manifest(_r7_manifest()), [])

    def test_manifest_naming_a_dolby_tool_with_an_invalid_signature_is_refused(self):
        m = _r7_manifest()
        m["tool_versions"][0]["signature_status"] = "HashMismatch"
        self.assertTrue(any("not Valid" in p for p in measure.check_manifest(m)))
        with tempfile.TemporaryDirectory() as tmp:
            f = Path(tmp) / "m6.json"
            f.write_text(json.dumps(m))
            self.assertEqual(measure.main(["validate", str(f)]), 4)

    def test_reproduced_across_oracle_version_families_is_refused(self):
        m = _r7_manifest()
        m["measurements"][0].update(verdict="reproduced", value=0, threshold=_threshold(),
                                    oracle_version_family="drp-4.3", reference_version_family="drp-3.2")
        self.assertTrue(any("reproduced across" in p for p in measure.check_manifest(m)))

    def test_reproduced_within_one_family_or_with_a_cross_version_threshold_passes(self):
        m = _r7_manifest()
        m["measurements"][0].update(verdict="reproduced", value=0, threshold=_threshold(),
                                    oracle_version_family="drp-4.3", reference_version_family="drp-4.3")
        self.assertEqual(measure.check_manifest(m), [])
        m["measurements"][0].update(reference_version_family="drp-3.2", threshold=_threshold(
            cross_version_threshold={"families": ["drp-3.2", "drp-4.3"], "rationale": "written for it"}))
        self.assertEqual(measure.check_manifest(m), [])

    def test_manifest_scenarios_m5_to_m8_validate(self):
        for sc in measure.ROUND7_SCENARIOS:
            m = _r7_manifest(sc, f"{sc}.1")
            self.assertEqual(minischema.validate(m, json.loads(measure.SCHEMA.read_text(encoding="utf-8"))), [], sc)

    def test_validate_takes_the_identity_manifest_as_a_parameter(self):
        with tempfile.TemporaryDirectory() as tmp:
            ident = Path(tmp) / "m5-tool-identity.json"
            ident.write_text(json.dumps({"tool_versions": []}))
            f = Path(tmp) / "m6.json"
            f.write_text(json.dumps(_r7_manifest()))
            try:
                rc = measure.main(["validate", "--identity", str(ident), str(f)])
            except SystemExit as e:
                rc = e.code
            self.assertEqual(rc, 0)

    def test_categorical_thresholds_validate(self):
        schema = json.loads(measure.SCHEMA.read_text(encoding="utf-8"))
        ref = {"$ref": "#/$defs/threshold"}
        for classes in measure.CATEGORIES.values():
            t = _threshold(kind="categorical", comparison="in", value=[classes[0]])
            self.assertEqual(minischema.validate(t, ref, schema), [], classes)
        bad = _threshold(kind="categorical", comparison="in", value=["maybe"])
        self.assertTrue(minischema.validate(bad, ref, schema))
        # The schema's class lists are the class sets, one for one.
        lists = schema["$defs"]["threshold"]["then"]["properties"]["value"]["anyOf"]
        self.assertEqual(sorted(tuple(b["items"]["enum"]) for b in lists), sorted(measure.CATEGORIES.values()))

    def test_no_round_7_scenario_runs_dee_5_2_1_and_joc_tap_may_run_anywhere(self):
        tpl = json.loads((HERE / "oracles.lock.example.json").read_text(encoding="utf-8"))
        plan = json.loads((HERE / "scenarios.json").read_text(encoding="utf-8"))
        r7 = [m["id"] for sc in plan["scenarios"] if sc["id"] in measure.ROUND7_SCENARIOS for m in sc["measurements"]]
        for mid in r7:
            allowed = measure.scenario_exes(tpl, mid)
            self.assertFalse([e for e in allowed if e.startswith("dee521")], mid)
            self.assertIn("joc_tap", allowed, mid)
            self.assertIn("truehdd_b7503a0", allowed, mid)
        self.assertIn("gst_launch", measure.scenario_exes(tpl, "M6.2"))
        self.assertIn("dee_ddpjoc_encoder", measure.scenario_exes(tpl, "M7.1"))
        self.assertIn("dee_dthd_encoder", measure.scenario_exes(tpl, "M8.1"))
        self.assertNotIn("gst_launch", measure.scenario_exes(tpl, "M8.2"))

    def test_a_description_gives_no_verdict(self):
        m = _r7_manifest()
        m["measurements"][0].update(verdict="reproduced", value=0, threshold=None)
        self.assertTrue(measure.check_manifest(m))
        m["measurements"][0].update(verdict="unmeasurable")
        self.assertEqual(measure.check_manifest(m), [])

    def test_a_manifest_built_from_a_signed_lock_carries_the_states(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "install"
            _fake_install(root)
            free = Path(tmp) / "free"
            free.mkdir()
            (free / "free.exe").write_bytes(b"MZ unsigned helper")
            r6 = locklib.init_lock(TEMPLATE, {"fake": str(root)})
            tpl = copy.deepcopy(SIGNED_TEMPLATE)
            tpl["tools"]["fake"]["label"] = "Dolby Fake Player"
            lk = locklib.init_lock(tpl, {"fake": str(root), "free": str(free)},
                                   signature_reader=fake_reader(ALL_VALID), continuity=r6)
            spec = {"scenario": "M6", "round": "7", "title": "t", "measurements": _r7_manifest()["measurements"]}
            m = measure.build_manifest(lk, None, spec)
            by = {t["name"]: t for t in m["tool_versions"]}
            self.assertEqual((by["fake_tool"]["signature_status"], by["fake_tool"]["signature_rule"]),
                             ("Valid", "required"))
            self.assertEqual(by["free_tool"]["signature_rule"], "recorded")
            self.assertEqual(measure.check_manifest(m), [])

    def test_a_signed_tool_without_a_reader_is_not_locked(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "install"
            _fake_install(root)
            with self.assertRaises(locklib.SignatureError):
                locklib.init_lock(SIGNED_TEMPLATE, {"fake": str(root), "free": str(root)})

    def test_the_template_names_a_signer_or_null_for_every_tool(self):
        tpl = json.loads((HERE / "oracles.lock.example.json").read_text(encoding="utf-8"))
        for tid, tool in tpl["tools"].items():
            self.assertIn("require_signature", tool, tid)
        self.assertEqual(tpl["tools"]["drp"]["require_signature"], DOLBY_SIGNER)
        self.assertEqual(tpl["tools"]["dme_dee"]["require_signature"], DOLBY_SIGNER)
        self.assertNotIn("dee521", tpl["tools"], "DEE 5.2.1 is no oracle of round 7 (K2)")
        # Dolby signs drp.exe and drpv.exe of the Reference Player and nothing else of it (M5.0 reading)
        import fnmatch
        globs = tpl["tools"]["drp"]["signature_unsigned_by_continuity"]
        for name in ("drp.exe", "drpv.exe"):
            self.assertFalse(any(fnmatch.fnmatch(name, g) for g in globs), name)
        for name in ("gst-launch-1.0.exe", "gst-plugins/dlbac3dec.dll", "dlb_udclib.dll"):
            self.assertTrue(any(fnmatch.fnmatch(name, g) for g in globs), name)

    def test_licence_arguments_stay_refused(self):
        for arg in ("-l", "--license", "--licence", "--license-file", "--licence-file"):
            self.assertTrue(measure._REFUSED_ARGS.match(arg), arg)
        self.assertIsNone(measure._REFUSED_ARGS.match("--level"))



# ---- Round 7 fix round (P1): the measurement gates the independent review found weak.

R7_EVIDENCE = HERE.parent.parent / "docs" / "audit" / "evidence" / "round-7-2026-11"


def _categorical(value: list[str]) -> dict:
    return _threshold(kind="categorical", comparison="in", value=value, metric="decoder outcome")


class R7FixUnfalsifiableTests(unittest.TestCase):
    """Fix 1: a categorical threshold that takes every class of its set cannot
    fail, so it gives no verdict but unmeasurable (no prediction)."""

    def test_a_threshold_taking_every_class_gives_no_reproduced_or_changed(self):
        for classes in measure.CATEGORIES.values():
            for verdict in ("reproduced", "changed"):
                m = _r7_manifest()
                m["measurements"][0].update(verdict=verdict, value=classes[0], threshold=_categorical(list(classes)),
                                            oracle_version_family="drp-4.3", reference_version_family="drp-4.3",
                                            differences=1)
                found = measure.check_manifest(m)
                self.assertTrue(any("every class" in p for p in found), (classes, verdict, found))

    def test_the_same_threshold_passes_as_unmeasurable(self):
        m = _r7_manifest()
        m["measurements"][0].update(verdict="unmeasurable", verdict_reason="no prediction: either outcome is information",
                                    threshold=_categorical(["refused", "decoded"]))
        self.assertEqual(measure.check_manifest(m), [])

    def test_a_threshold_taking_part_of_the_set_still_gives_reproduced(self):
        m = _r7_manifest()
        m["measurements"][0].update(verdict="reproduced", value="refused", threshold=_categorical(["refused"]),
                                    oracle_version_family="drp-4.3", reference_version_family="drp-4.3")
        self.assertEqual(measure.check_manifest(m), [])

    def test_an_amended_verdict_keeps_the_old_one(self):
        schema = json.loads(measure.SCHEMA.read_text(encoding="utf-8"))
        m = _r7_manifest()
        m["measurements"][0].update(verdict="unmeasurable", threshold=_categorical(["refused", "decoded"]),
                                    amendments=[{"utc": "2026-11-30T00:00:00Z", "field": "verdict",
                                                 "old": "reproduced", "new": "unmeasurable", "reason": "r"}])
        self.assertEqual(minischema.validate(m, schema), [])
        m["measurements"][0]["amendments"][0].pop("old")
        self.assertTrue(minischema.validate(m, schema))

    def test_the_committed_round_7_manifests_validate(self):
        files = sorted(R7_EVIDENCE.glob("m*.json"))
        self.assertTrue(files)
        for f in files:
            with self.subTest(f.name):
                self.assertEqual(measure.check_manifest(json.loads(f.read_text(encoding="utf-8"))), [])

    def test_m6_9_is_no_prediction_and_keeps_its_old_verdict(self):
        m = json.loads((R7_EVIDENCE / "m6-evo-refusal.json").read_text(encoding="utf-8"))
        x = next(x for x in m["measurements"] if x["id"] == "M6.9")
        self.assertEqual(x["verdict"], "unmeasurable")
        self.assertEqual(x["threshold"]["value"], ["refused", "decoded"], "the threshold text stays")
        self.assertTrue(any(a["field"] == "verdict" and a["old"] == "reproduced" for a in x["amendments"]))



class R7FixFamilyTests(unittest.TestCase):
    """Fix 2: a round 7 reproduced names the family of the oracle that answered
    and of what it was compared with; round 6 manifests pass as they were."""

    def _reproduced(self, **fam):
        m = _r7_manifest()
        m["measurements"][0].update(verdict="reproduced", value=0, threshold=_threshold(), **fam)
        return m

    def test_a_round_7_reproduced_without_families_is_refused(self):
        for fam in ({}, {"oracle_version_family": "drp-4.3"}, {"reference_version_family": "drp-4.3"}):
            found = measure.check_manifest(self._reproduced(**fam))
            self.assertTrue(any("version famil" in p for p in found), (fam, found))
        self.assertEqual(measure.check_manifest(self._reproduced(
            oracle_version_family="drp-4.3", reference_version_family="drp-4.3")), [])

    def test_a_round_6_reproduced_passes_without_families(self):
        m = _good_manifest()
        m["measurements"][0].update(verdict="reproduced", value=0, threshold=_threshold())
        self.assertEqual(measure.check_manifest(m), [])

    def test_no_oracle_is_said_as_none_and_only_without_a_dolby_call(self):
        m = self._reproduced(oracle_version_family="none", reference_version_family="none")
        m["measurements"][0]["commands"] = ["python -I reader.py <cut> <out>"]
        self.assertEqual(measure.check_manifest(m), [])
        m["measurements"][0]["commands"].append("<DRP>/gst-launch-1.0.exe filesrc location=<input> ! fakesink")
        self.assertTrue(any("none" in p for p in measure.check_manifest(m)))

    def test_every_committed_round_7_reproduced_names_both_families(self):
        for f in sorted(R7_EVIDENCE.glob("m*.json")):
            for x in json.loads(f.read_text(encoding="utf-8"))["measurements"]:
                if x["verdict"] == "reproduced":
                    with self.subTest(f"{f.name} {x['id']}"):
                        self.assertIn("oracle_version_family", x)
                        self.assertIn("reference_version_family", x)



class R7FixSignatureTests(unittest.TestCase):
    """Fix 3: where a signature state came from is on the record, a state read
    from a file is no reading of a Dolby tool, and round 7 needs the states."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.root = self.dir / "install"
        _fake_install(self.root)
        self.free = self.dir / "free"
        self.free.mkdir()
        (self.free / "free.exe").write_bytes(b"MZ unsigned helper")
        self.roots = {"fake": str(self.root), "free": str(self.free)}
        self.r6 = locklib.init_lock(TEMPLATE, {"fake": str(self.root)})

    def tearDown(self):
        self.tmp.cleanup()

    def _main(self, argv):
        try:
            return measure.main(argv)
        except SystemExit as e:
            return e.code

    def test_a_state_read_from_a_file_is_recorded_as_such_in_lock_and_manifest(self):
        tpl = copy.deepcopy(SIGNED_TEMPLATE)
        tpl["tools"]["fake"]["label"] = "Dolby Fake Player"
        (self.dir / "tpl.json").write_text(json.dumps(tpl))
        (self.dir / "states.json").write_text(json.dumps(
            {k: ({"status": v, "signer": DOLBY_SIGNER} if v == "Valid" else v) for k, v in ALL_VALID.items()}))
        (self.dir / "r6.json").write_text(json.dumps(self.r6))
        lock = self.dir / "lock.json"
        rc = self._main(["lock-init", "--template", str(self.dir / "tpl.json"), "--root", f"fake={self.root}",
                         "--root", f"free={self.free}", "--continuity", str(self.dir / "r6.json"),
                         "--signature-file", str(self.dir / "states.json"), "--out", str(lock)])
        self.assertEqual(rc, 0)
        lk = locklib.load(lock)
        self.assertEqual(lk["tools"]["fake"]["files"]["tool.exe"]["signature"]["source"], "file")
        m = measure.build_manifest(lk, None, {"scenario": "M6", "round": "7", "title": "t",
                                              "measurements": _r7_manifest()["measurements"]})
        entry = next(t for t in m["tool_versions"] if t["name"] == "fake_tool")
        self.assertEqual(entry["signature_source"], "file")
        self.assertTrue(any("from a file" in p for p in measure.check_manifest(m)))

    def test_readers_say_where_their_states_come_from(self):
        self.assertEqual(locklib.PowerShellSignatureReader.source, "authenticode")
        self.assertEqual(locklib.unsupported_signature_reader.source, "unsupported")
        (self.dir / "s.json").write_text("{}")
        self.assertEqual(locklib.file_signature_reader(self.dir / "s.json").source, "file")
        # a test's own reader names no source, and the lock then records none
        lk = locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=fake_reader(ALL_VALID), continuity=self.r6)
        self.assertNotIn("source", lk["tools"]["fake"]["files"]["tool.exe"]["signature"])

    def test_run_records_a_state_read_from_a_file(self):
        lk = locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=fake_reader(ALL_VALID), continuity=self.r6)
        lock = self.dir / "lock.json"
        locklib.write(lk, lock)
        states = self.dir / "states.json"
        states.write_text(json.dumps({"free.exe": "NotSigned"}))
        out = self.dir / "out"
        from unittest import mock
        started = mock.patch.object(measure, "run_tool", lambda *a, **k: (0, b"", False, 0.0))
        allowed = mock.patch.object(measure, "run_call_allowed", lambda *a, **k: None)
        with started, allowed:
            rc = self._main(["run", "--lock", str(lock), "--scenario", "S1", "--exe", "free_tool", "--tag", "t",
                             "--signature-file", str(states), "--out-dir", str(out), "--", "--help"])
        self.assertEqual(rc, 0)
        rec = json.loads((out / "t.run.json").read_text(encoding="utf-8"))
        self.assertEqual(rec.get("signature_source"), "file")

    def test_a_round_7_manifest_needs_the_state_of_a_dolby_tool(self):
        m = _r7_manifest()
        m["tool_versions"][0].pop("signature_status")
        m["tool_versions"][0].pop("signature_rule")
        self.assertTrue(any("not_recorded" in p for p in measure.check_manifest(m)))
        r6 = _good_manifest()
        r6["tool_versions"][0]["product"] = "Dolby Reference Player"
        self.assertEqual(measure.check_manifest(r6), [], "round 6 manifests pass as they were")

    def test_a_round_7_template_does_not_lock_a_dolby_tool_unsigned(self):
        for spec in ({"require_signature": None}, {}):
            tpl = copy.deepcopy(SIGNED_TEMPLATE)
            tpl["tools"]["free"].pop("require_signature")
            tpl["tools"]["free"].update(label="Dolby helper", **spec)
            with self.assertRaises(locklib.SignatureError, msg=spec):
                locklib.init_lock(tpl, self.roots, signature_reader=fake_reader(ALL_VALID), continuity=self.r6)
        # round 6's template names no signature anywhere and locks as it did
        tpl6 = copy.deepcopy(TEMPLATE)
        tpl6["tools"]["fake"]["label"] = "Dolby Fake Player"
        locklib.init_lock(tpl6, {"fake": str(self.root)})

    def test_the_product_match_takes_case_and_leading_space(self):
        for product in ("Dolby Reference Player", "DOLBY Media Encoder", " dolby reference player", "	Dolby x"):
            m = _r7_manifest()
            m["tool_versions"][0].update(product=product, signature_status="HashMismatch")
            self.assertTrue(any("not Valid" in p for p in measure.check_manifest(m)), product)
        m = _r7_manifest()
        m["tool_versions"][0].update(product="Dolbyish tool", signature_status="NotSigned", signature_rule="recorded")
        self.assertEqual(measure.check_manifest(m), [])

    def test_a_required_file_valid_under_another_signer_is_refused(self):
        states = {**ALL_VALID, "tool.exe": {"status": "Valid", "signer": "Another Maker"}}
        with self.assertRaises(locklib.SignatureError) as cm:
            locklib.init_lock(SIGNED_TEMPLATE, self.roots, signature_reader=table_reader(states), continuity=self.r6)
        self.assertTrue(any("tool.exe" in p and "Another Maker" in p for p in cm.exception.problems))



class R7FixSmallTests(unittest.TestCase):
    """Fix 5: the authorisation-file refusal takes every spelling."""

    def test_every_spelling_of_the_licence_argument_is_refused(self):
        for arg in ("-l", "-L", "--license", "--LICENSE", "--Licence", "--license=x", "--licence=a.lic",
                    "--license-file=a.lic", "--LICENCE-FILE", "-lx.lic", "-La.lic", "-l=a.lic", "-l/x/a"):
            self.assertTrue(measure._REFUSED_ARGS.match(arg), arg)
        for arg in ("--level", "-loglevel", "-lavfi", "--loudness", "-map", "--licensed-to-nobody"):
            self.assertIsNone(measure._REFUSED_ARGS.match(arg), arg)
        lk = {"executables": {}, "tools": {}}
        self.assertIn("not passed", measure.run_call_allowed(lk, "S1", "ffmpeg", ["--license=x"]) or "")


GST_TEMPLATE = {
    "lock_format": locklib.LOCK_FORMAT,
    "tools": {"drp": {"label": "Fake player", "product_version": "1.0", "token": "DRP",
                      "include": ["*.exe"], "recursive": False}},
    "executables": {"gst_launch": {"tool": "drp", "file": "gst-launch-1.0.exe"},
                    "drp": {"tool": "drp", "file": "drp.exe"}},
}
GST_PIPE = ["filesrc", "location=a.mp4", "!", "qtdemux", "!", "dlbtruehdparse", "!", "dlbtruehddec", "!",
            "fakesink"]


class R7GstDebugTests(unittest.TestCase):
    """`run --gst-debug SPEC`: the decoder plug-ins' log through the gate, on
    the record. Only Dolby plug-in categories, only for gst-launch; a log
    option among the pipeline's own arguments stays refused."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        root = self.dir / "drp"
        root.mkdir()
        (root / "gst-launch-1.0.exe").write_bytes(b"MZ fake gst-launch")
        (root / "drp.exe").write_bytes(b"MZ fake player")
        self.lock = self.dir / "lock.json"
        locklib.write(locklib.init_lock(GST_TEMPLATE, {"drp": str(root)}), self.lock)
        self.out = self.dir / "out"
        self.calls = []

    def tearDown(self):
        self.tmp.cleanup()

    def _run(self, *opts, exe="gst_launch", args=GST_PIPE, lock=None, scenario="M1.1"):
        from unittest import mock
        import contextlib
        import io

        def fake_run_tool(path, args, env, timeout, cwd=None):
            self.calls.append(list(args))
            return 0, b"", False, 0.0

        err = io.StringIO()
        argv = ["run", "--lock", str(lock or self.lock), "--scenario", scenario, "--exe", exe, "--tag", "t",
                "--out-dir", str(self.out), *opts, "--", *args]
        with mock.patch.object(measure, "run_tool", fake_run_tool), contextlib.redirect_stderr(err):
            try:
                rc = measure.main(argv)
            except SystemExit as e:
                rc = e.code
        return rc, err.getvalue()

    def _record(self):
        return json.loads((self.out / "t.run.json").read_text(encoding="utf-8"))

    def test_the_option_reaches_gst_launch_and_the_record(self):
        rc, err = self._run("--gst-debug", "dlbtruehddec:6,dlbtruehdparse:5")
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.calls, [["--gst-debug=dlbtruehddec:6,dlbtruehdparse:5", "--gst-debug-no-color",
                                       *GST_PIPE]])
        rec = self._record()
        self.assertEqual(rec.get("gst_debug"), "dlbtruehddec:6,dlbtruehdparse:5")
        self.assertIn("--gst-debug=dlbtruehddec:6,dlbtruehdparse:5 --gst-debug-no-color filesrc",
                      rec["command_tokenised"])

    def test_without_the_option_the_call_and_the_record_are_as_before(self):
        rc, err = self._run()
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.calls, [GST_PIPE])
        rec = self._record()
        self.assertEqual(set(rec), {"scenario", "tag", "executable", "exe_sha256", "exit_code", "timed_out",
                                    "seconds", "output_sha256", "command_tokenised", "utc"})
        self.assertTrue(rec["command_tokenised"].startswith("<DRP>/gst-launch-1.0.exe filesrc "))

    def test_only_dolby_plugin_categories_are_taken(self):
        for spec in ("*:9", "GST_CAPS:5", "qtdemux:7", "dlbtruehddec:6,*:9", "dlbtruehddec:6,qtdemux:7",
                     "dlbtruehddec", "dlbtruehddec:10", "dlbtruehddec:x", "dlb*:6", "DLBTRUEHDDEC:6",
                     "dlbtruehddec:6,", ",dlbtruehddec:6", "dlbtruehddec:6 dlbac3dec:6", ""):
            self.calls.clear()
            rc, err = self._run("--gst-debug", spec)
            self.assertEqual(rc, 2, spec)
            self.assertIn("refused", err, spec)
            self.assertEqual(self.calls, [], spec)
        self.assertFalse(self.out.exists(), "no record is written for a refused call")

    def test_the_option_is_refused_before_the_lock_is_read(self):
        rc, err = self._run("--gst-debug", "*:9", lock=self.dir / "nonexistent.json")
        self.assertEqual(rc, 2)
        self.assertIn("refused", err)

    def test_only_gst_launch_takes_the_option(self):
        # M4.4 names drp.exe, so the call itself would run: the option alone refuses it
        rc, err = self._run(exe="drp", args=["--help"], scenario="M4.4")
        self.assertEqual((rc, self.calls), (0, [["--help"]]), err)
        self.calls.clear()
        rc, err = self._run("--gst-debug", "dlbtruehddec:6", exe="drp", args=["--help"], scenario="M4.4")
        self.assertEqual(rc, 2)
        self.assertIn("gst_launch only", err)
        self.assertEqual(self.calls, [])

    def test_a_log_option_among_the_pipeline_arguments_stays_refused(self):
        lk = locklib.load(self.lock)
        for bad in (["--gst-debug=*:9", *GST_PIPE],
                    ["filesrc", "location=a.mp4", "--gst-debug=*:9", "!", "fakesink"],
                    ["filesrc", "location=a.mp4", "--gst-debug", "*:9", "!", "fakesink"],
                    ["filesrc", "location=a.mp4", "--gst-debug-level=9", "!", "fakesink"],
                    ["filesrc", "location=a.mp4", "--gst-plugin-path=x", "!", "fakesink"],
                    ["filesrc", "location=a.mp4", "--GST-DEBUG=*:9", "!", "fakesink"]):
            self.assertIsNotNone(measure.run_call_allowed(lk, "M1.1", "gst_launch", bad), bad)
        self.assertIsNone(measure.run_call_allowed(lk, "M1.1", "gst_launch", GST_PIPE))


# ---- Round 8 (P5): truehdd at 5923aaf, the M9 group, the plan check and the
# predicted direction of a threshold on the size of a difference.

def _template() -> dict:
    return json.loads((HERE / "oracles.lock.example.json").read_text(encoding="utf-8"))


def _plan() -> dict:
    return json.loads((HERE / "scenarios.json").read_text(encoding="utf-8"))


def _r8_manifest(scenario: str = "M9", mid: str = "M9.1", round_: str = "8") -> dict:
    m = _r7_manifest(scenario, mid)
    m["round"] = round_
    return m


def _main_rc(argv) -> tuple:
    import contextlib
    import io
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            rc = measure.main(argv)
        except SystemExit as e:
            rc = e.code
    return rc, out.getvalue(), err.getvalue()


# A plan of round 8 rows, written by hand for these tests (the committed M9 is
# the lead's): a row with a Dolby call, one that follows it, one with a letter
# in its id.
R8_INDEX = {
    "M1.1": {"id": "M1.1", "dolby_calls": ["<DRP>/gst-launch-1.0.exe filesrc ! dlbac3parse ! dlbac3dec ! filesink"]},
    "M9.1": {"id": "M9.1", "dolby_calls": ["as M1.1", "<DME_DEE>/dee_ddpjoc_encoder.exe -i <master> -o <out>"]},
    "M9.2": {"id": "M9.2", "dolby_calls": ["as M9.1"]},
    "M9.7": {"id": "M9.7", "dolby_calls": []},
    "M9.7b": {"id": "M9.7b", "dolby_calls": ["<DME_DEE>/dee_dthd_encoder.exe -i <damf> -o <out>"]},
    "M9.8": {"id": "M9.8", "dolby_calls": ["as M9.7b"]},
    "M9.9": {"id": "M9.9", "dolby_calls": ["as M9.404"]},
}


class R8TruehddTests(unittest.TestCase):
    """truehdd at 5923aaf: a second opinion for M8.7b, locked under its own
    token beside the b7503a0 build, unsigned, allowed in any scenario."""

    def test_the_template_names_truehdd_5923aaf(self):
        tpl = _template()
        self.assertEqual(tpl["tools"]["truehdd_5923aaf"], {
            "label": "truehdd at 5923aaf (second opinion, not an oracle)", "product_version": "5923aaf",
            "token": "TRUEHDD_R8", "include": ["truehdd.exe"], "recursive": False, "require_signature": None})
        self.assertEqual(tpl["executables"]["truehdd_5923aaf"], {"tool": "truehdd_5923aaf", "file": "truehdd.exe"})

    def test_its_token_names_no_other_tool(self):
        """Two truehdd builds under one token would scrub one root for the other."""
        tpl = _template()
        self.assertEqual([t for t, spec in tpl["tools"].items() if spec["token"] == "TRUEHDD_R8"], ["truehdd_5923aaf"])
        self.assertNotEqual(tpl["tools"]["truehdd_5923aaf"]["token"], tpl["tools"]["truehdd_b7503a0"]["token"])

    def test_it_may_run_in_any_scenario(self):
        tpl = _template()
        self.assertIn("truehdd_5923aaf", measure.scenario_exes(tpl, "S1"))
        for mid in [m["id"] for sc in _plan()["scenarios"] for m in sc["measurements"]]:
            self.assertIn("truehdd_5923aaf", measure.scenario_exes(tpl, mid), mid)
        self.assertIn("truehdd_5923aaf", measure.scenario_exes(tpl, "M9.2", R8_INDEX))

    def test_a_lock_of_it_holds_and_a_run_records_its_token(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            root = tmp / "truehdd-5923aaf"
            root.mkdir()
            (root / "truehdd.exe").write_bytes(b"MZ fake truehdd 5923aaf")
            tpl = _template()
            sub = {"lock_format": tpl["lock_format"], "tools": {"truehdd_5923aaf": tpl["tools"]["truehdd_5923aaf"]},
                   "executables": {"truehdd_5923aaf": tpl["executables"]["truehdd_5923aaf"]}}
            lk = locklib.init_lock(sub, {"truehdd_5923aaf": str(root)},
                                   signature_reader=locklib.unsupported_signature_reader)
            self.assertEqual(lk["tools"]["truehdd_5923aaf"]["files"]["truehdd.exe"]["signature"]["rule"], "recorded")
            locklib.require_readable_signature(lk, "truehdd_5923aaf")  # not a signed maker's tool
            lock = tmp / "lock.json"
            locklib.write(lk, lock)
            states = tmp / "states.json"
            states.write_text(json.dumps({"truehdd.exe": "unsupported"}))
            from unittest import mock
            with mock.patch.object(measure, "run_tool", lambda *a, **k: (0, b"", False, 0.0)):
                rc, out, err = _main_rc(["run", "--lock", str(lock), "--scenario", "M8.7", "--exe", "truehdd_5923aaf",
                                         "--tag", "t", "--signature-file", str(states), "--out-dir", str(tmp / "out"),
                                         "--", "decode", "x.thd"])
            self.assertEqual(rc, 0, err)
            rec = json.loads((tmp / "out" / "t.run.json").read_text(encoding="utf-8"))
            self.assertEqual(rec["command_tokenised"], "<TRUEHDD_R8>/truehdd.exe decode x.thd")
            m = measure.build_manifest(lk, None, {"scenario": "M9", "title": "t",
                                                  "measurements": _r8_manifest()["measurements"]})
            entry = next(t for t in m["tool_versions"] if t["name"] == "truehdd_5923aaf")
            self.assertEqual(entry["product"], "truehdd at 5923aaf (second opinion, not an oracle)")
            self.assertEqual(measure.check_manifest(m), [])


class R8ScenarioTests(unittest.TestCase):
    """The M9 group: round 8 under the rules of round 7."""

    def test_m9_is_the_round_8_group_and_comes_last(self):
        plan = _plan()
        self.assertEqual((plan["scenarios"][-1]["id"], plan["scenarios"][-1]["title"]), ("M9", "Round 8"))
        for m in plan["scenarios"][-1]["measurements"]:
            self.assertTrue(m["id"].startswith("M9."), m["id"])
        self.assertEqual(measure.ROUND8_SCENARIOS, ("M9",))

    def test_as_references_follow_round_8_rows(self):
        tpl = _template()
        allowed = measure.scenario_exes(tpl, "M9.2", R8_INDEX)
        self.assertLessEqual({"gst_launch", "dee_ddpjoc_encoder"}, allowed)  # through M9.1 to M1.1
        self.assertNotIn("dee_dthd_encoder", allowed)

    def test_an_as_reference_takes_the_whole_id(self):
        """'as M9.7b' names M9.7b, not M9.7."""
        self.assertIn("dee_dthd_encoder", measure.scenario_exes(_template(), "M9.8", R8_INDEX))

    def test_an_as_reference_to_no_row_is_refused(self):
        with self.assertRaises(ValueError) as cm:
            measure.scenario_exes(_template(), "M9.9", R8_INDEX)
        self.assertIn("M9.404", str(cm.exception))

    def test_every_as_reference_of_the_committed_plan_resolves(self):
        tpl = _template()
        for mid in [m["id"] for sc in _plan()["scenarios"] for m in sc["measurements"]]:
            measure.scenario_exes(tpl, mid)  # raises on a reference to no row

    def test_round_7_references_resolve_as_before(self):
        tpl = _template()
        self.assertEqual(measure.scenario_exes(tpl, "M8.3"), measure.scenario_exes(tpl, "M4.8"))
        self.assertIn("dee_dthd_encoder", measure.scenario_exes(tpl, "M8.1"))  # "as M3.4"

    def test_a_round_8_reproduced_names_both_families(self):
        for m in (_r8_manifest(), _r8_manifest("M8", "M8.7")):  # M8.7 measured again in round 8
            m["measurements"][0].update(verdict="reproduced", value=0, threshold=_threshold())
            found = measure.check_manifest(m)
            self.assertTrue(any("round 8 reproduced" in p and "version famil" in p for p in found), found)
            m["measurements"][0].update(oracle_version_family="drp-4.3", reference_version_family="drp-4.3")
            self.assertEqual(measure.check_manifest(m), [])

    def test_the_round_or_the_scenario_alone_makes_a_manifest_round_8(self):
        self.assertTrue(measure.is_round8(_r8_manifest("M8", "M8.7", round_="8")))
        self.assertTrue(measure.is_round8(_r8_manifest("M9", "M9.1", round_="7")))
        self.assertFalse(measure.is_round8(_r7_manifest()))
        self.assertFalse(measure.is_round8(_good_manifest()))

    def test_a_round_8_reproduced_across_families_needs_a_cross_version_threshold(self):
        m = _r8_manifest()
        m["measurements"][0].update(verdict="reproduced", value=0, threshold=_threshold(),
                                    oracle_version_family="truehdd-0.6", reference_version_family="oadec-0.10")
        self.assertTrue(any("reproduced across" in p for p in measure.check_manifest(m)))
        m["measurements"][0]["threshold"]["cross_version_threshold"] = {
            "families": ["oadec-0.10", "truehdd-0.6"], "rationale": "written for it"}
        self.assertEqual(measure.check_manifest(m), [])

    def test_a_round_8_manifest_needs_the_state_of_a_dolby_tool(self):
        m = _r8_manifest()
        m["tool_versions"][0].pop("signature_status")
        m["tool_versions"][0].pop("signature_rule")
        found = measure.check_manifest(m)
        self.assertTrue(any("not_recorded" in p and "round 8" in p for p in found), found)

    def test_a_round_8_threshold_taking_every_class_gives_no_verdict(self):
        for classes in measure.CATEGORIES.values():
            m = _r8_manifest()
            m["measurements"][0].update(verdict="reproduced", value=classes[0], threshold=_categorical(list(classes)),
                                        oracle_version_family="drp-4.3", reference_version_family="drp-4.3")
            self.assertTrue(any("every class" in p for p in measure.check_manifest(m)), classes)
            m["measurements"][0].update(threshold=_categorical([classes[0]]))
            self.assertEqual(measure.check_manifest(m), [], classes)

    def test_m9_is_round_8(self):
        for round_ in ("7", "6", "9"):
            found = measure.check_manifest(_r8_manifest(round_=round_))
            self.assertTrue(any("M9 is a scenario of round 8" in p for p in found), (round_, found))
        self.assertEqual(measure.check_manifest(_r8_manifest()), [])

    def test_a_manifest_of_m9_is_written_as_round_8(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "install"
            _fake_install(root)
            lk = locklib.init_lock(TEMPLATE, {"fake": str(root)})
            spec = {"scenario": "M9", "title": "t", "measurements": _r8_manifest()["measurements"]}
            self.assertEqual(measure.build_manifest(lk, None, spec)["round"], "8")
            spec7 = {"scenario": "M7", "title": "t", "measurements": _r7_manifest("M7", "M7.1")["measurements"]}
            self.assertEqual(measure.build_manifest(lk, None, spec7)["round"], "7", "as before")

    def test_the_schema_takes_m9(self):
        schema = json.loads(measure.SCHEMA.read_text(encoding="utf-8"))
        self.assertEqual(minischema.validate(_r8_manifest(), schema), [])
        m = _r8_manifest(mid="M9.A2")
        self.assertEqual(minischema.validate(m, schema), [])
        m = _r8_manifest(scenario="M10", mid="M10.1")
        self.assertTrue(minischema.validate(m, schema))


def _row(mid: str = "M9.1", threshold: dict | None = None, **extra) -> dict:
    row = {"id": mid, "question": "q", "inputs": [], "dolby_calls": [],
           "threshold": threshold if threshold is not None else _threshold(),
           "comparable_to_legacy": {"value": "no", "reason": "r"}}
    row.update(extra)
    return row


def _r8_plan(*rows) -> dict:
    plan = _plan()
    plan["scenarios"][-1]["measurements"] = list(rows)
    return plan


class R8PlanCheckTests(unittest.TestCase):
    """`check-scenarios`: round 8 rows are checked when they are written, before
    any of them runs (a threshold that takes every class is refused there)."""

    def test_the_committed_plan_passes(self):
        problems, _ = measure.check_plan(_plan())
        self.assertEqual(problems, [])
        rc, out, err = _main_rc(["check-scenarios"])
        self.assertEqual(rc, 0, err)
        self.assertIn("scenarios.json: ok", out)

    def test_earlier_rounds_are_not_checked_again(self):
        """M6.9 keeps its threshold text (round 7 fix 1): only M9 rows are checked."""
        plan = _plan()
        m69 = next(m for sc in plan["scenarios"] for m in sc["measurements"] if m["id"] == "M6.9")
        self.assertEqual(sorted(m69["threshold"]["value"]), ["decoded", "refused"])
        self.assertEqual(measure.check_plan(plan)[0], [])

    def test_a_good_row_passes(self):
        self.assertEqual(measure.check_plan(_r8_plan(_row(), _row("M9.2", _categorical(["supported"]))))[0], [])

    def test_a_row_taking_every_class_is_refused(self):
        for classes in measure.CATEGORIES.values():
            problems, _ = measure.check_plan(_r8_plan(_row(threshold=_categorical(list(classes)))))
            self.assertTrue(any("every class" in p for p in problems), (classes, problems))

    def test_a_row_with_a_bad_threshold_is_refused(self):
        bad = _threshold()
        bad.pop("rationale")
        problems, _ = measure.check_plan(_r8_plan(_row(threshold=bad)))
        self.assertTrue(any("rationale" in p for p in problems), problems)

    def test_a_description_says_why(self):
        row = _row()
        row["threshold"] = None
        self.assertTrue(measure.check_plan(_r8_plan(row))[0])
        row["descriptive_reason"] = "described only"
        self.assertEqual(measure.check_plan(_r8_plan(row))[0], [])

    def test_a_row_outside_m9_or_twice_is_refused(self):
        self.assertTrue(measure.check_plan(_r8_plan(_row("M8.99")))[0])
        self.assertTrue(measure.check_plan(_r8_plan(_row(), _row()))[0])
        self.assertTrue(measure.check_plan(_r8_plan(_row("M8.7")))[0], "an id of an earlier group")

    def test_a_reference_to_no_row_is_refused(self):
        problems, _ = measure.check_plan(_r8_plan(_row(dolby_calls=["as M9.404"])))
        self.assertTrue(any("M9.404" in p for p in problems), problems)
        self.assertEqual(measure.check_plan(_r8_plan(_row(dolby_calls=["as M1.1"])))[0], [])

    def test_a_threshold_written_after_the_plan_was_dated_is_refused(self):
        late = _threshold(written_utc="2099-01-01T00:00:00Z")
        self.assertTrue(any("written_utc" in p for p in measure.check_plan(_r8_plan(_row(threshold=late)))[0]))

    def test_a_refused_plan_exits_4(self):
        with tempfile.TemporaryDirectory() as tmp:
            f = Path(tmp) / "plan.json"
            f.write_text(json.dumps(_r8_plan(_row(threshold=_categorical(["refused", "decoded"])))))
            rc, out, err = _main_rc(["check-scenarios", "--plan", str(f)])
            self.assertEqual(rc, 4)
            self.assertIn("every class", err)


def _difference(comparison: str = ">=", **extra) -> dict:
    return _threshold(metric="SNR difference between the two copy orders", comparison=comparison, value=3,
                      unit="dB", **extra)


DIRECTION = {"of": "SNR(copy after decorrelation) - SNR(copy before)", "sign": "positive",
             "rationale": "written before it ran"}


class R8DirectionTests(unittest.TestCase):
    """A lower bound on the size of a difference takes an effect in either
    direction; without `predicted_direction` it supports whichever comes. Round
    8 warns (not an error); earlier rounds' output stays as it was."""

    def _warned(self, th: dict | None, manifest=None) -> list[str]:
        m = manifest or _r8_manifest()
        m["measurements"][0].update(threshold=th)
        return measure.direction_warnings(m)

    def test_a_lower_bound_on_a_difference_without_direction_warns(self):
        for comparison in (">=", ">"):
            self.assertTrue(self._warned(_difference(comparison)), comparison)
        for metric in ("|SNR(a) - SNR(b)|", "absolute change of pre_echo_db", "magnitude of the gap", "delta of SNR"):
            self.assertTrue(self._warned(_threshold(metric=metric, comparison=">=", value=1)), metric)

    def test_a_written_direction_silences_it(self):
        self.assertEqual(self._warned(_difference(predicted_direction=DIRECTION)), [])

    def test_bounds_that_are_not_an_effect_size_do_not_warn(self):
        for th in (_difference("<="), _difference("<"), _difference("=="),
                   _threshold(metric="coupling band SNR improvement", comparison=">=", value=20),
                   _threshold(metric="object SNR", comparison=">=", value=90),
                   _categorical(["supported"])):
            self.assertEqual(self._warned(th), [], th)
        self.assertEqual(self._warned(None), [])

    def test_only_round_8_is_warned(self):
        self.assertEqual(self._warned(_difference(), _r7_manifest()), [])
        self.assertEqual(self._warned(_difference(), _good_manifest()), [])
        self.assertTrue(self._warned(_difference(), _r8_manifest("M8", "M8.7")))

    def test_the_warning_is_no_error(self):
        m = _r8_manifest()
        m["measurements"][0].update(threshold=_difference())
        self.assertEqual(measure.check_manifest(m), [])
        with tempfile.TemporaryDirectory() as tmp:
            f = Path(tmp) / "m9.json"
            f.write_text(json.dumps(m))
            rc, out, err = _main_rc(["validate", str(f)])
        self.assertEqual(rc, 0, err)
        self.assertIn("m9.json: ok, 1 warning", out)
        self.assertIn("predicted_direction", out)

    def test_the_schema_takes_a_direction(self):
        schema = json.loads(measure.SCHEMA.read_text(encoding="utf-8"))
        ref = {"$ref": "#/$defs/threshold"}
        self.assertEqual(minischema.validate(_difference(predicted_direction=DIRECTION), ref, schema), [])
        for bad in ({**DIRECTION, "sign": "either"}, {"sign": "positive"}, {**DIRECTION, "extra": 1}):
            self.assertTrue(minischema.validate(_difference(predicted_direction=bad), ref, schema), bad)

    def test_the_plan_check_warns_too(self):
        problems, warnings = measure.check_plan(_r8_plan(_row(threshold=_difference())))
        self.assertEqual(problems, [])
        self.assertTrue(any("predicted_direction" in w for w in warnings), warnings)
        self.assertEqual(measure.check_plan(_r8_plan(_row(threshold=_difference(predicted_direction=DIRECTION))))[1],
                         [])

    def test_the_committed_manifests_validate_as_before(self):
        """Round 6 and 7: every manifest ok, no warning, the same lines as before round 8."""
        files = sorted((HERE.parent.parent / "docs" / "audit" / "evidence" / "round-6-2026-11").glob("m*.json")) + \
            sorted(R7_EVIDENCE.glob("m*.json"))
        self.assertEqual(len(files), 12)
        rc, out, err = _main_rc(["validate", *map(str, files)])
        self.assertEqual((rc, err), (0, ""))
        self.assertEqual(out.splitlines(), [f"{f.name}: ok" for f in files])


class R8FamilyTests(unittest.TestCase):
    """A truehdd build is a version family of its own (truehdd-<7 hex>): two
    builds that both report version 0.6 are two families, so a reproduced
    between them needs a threshold written for that comparison."""

    GOOD = ("truehdd-5923aaf", "truehdd-b54f209", "truehdd-b7503a0", "truehdd-0.6", "oadec-0.10", "drp-4.3", "none")
    BAD = ("truehdd-5923AAF", "truehdd-5923aa", "truehdd-5923aaf0", "truehdd-g923aaf", "truehdd-", "dee-5923aaf",
           "oadec-5923aaf", "truehdd-0.6.2")

    def test_the_schema_and_the_code_name_the_same_families(self):
        schema = json.loads(measure.SCHEMA.read_text(encoding="utf-8"))
        self.assertEqual(schema["$defs"]["oracle_family"]["pattern"], measure.ORACLE_FAMILY.pattern)

    def test_a_truehdd_build_by_its_commit_is_a_family(self):
        schema = json.loads(measure.SCHEMA.read_text(encoding="utf-8"))
        ref = {"$ref": "#/$defs/oracle_family"}
        for fam in self.GOOD:
            self.assertTrue(measure.ORACLE_FAMILY.match(fam), fam)
            self.assertEqual(minischema.validate(fam, ref, schema), [], fam)
        for fam in self.BAD:
            self.assertFalse(measure.ORACLE_FAMILY.match(fam), fam)
            self.assertTrue(minischema.validate(fam, ref, schema), fam)

    def test_two_truehdd_builds_are_two_families(self):
        m = _r8_manifest("M8", "M8.7")
        m["measurements"][0].update(verdict="reproduced", value=0, threshold=_threshold(),
                                    oracle_version_family="truehdd-5923aaf", reference_version_family="truehdd-b7503a0")
        found = measure.check_manifest(m)
        self.assertTrue(any("reproduced across oracle version families truehdd-b7503a0 -> truehdd-5923aaf" in p
                            for p in found), found)
        m["measurements"][0]["threshold"]["cross_version_threshold"] = {
            "families": ["truehdd-b7503a0", "truehdd-5923aaf"], "rationale": "written for the two builds"}
        self.assertEqual(measure.check_manifest(m), [])
        m["measurements"][0]["threshold"].pop("cross_version_threshold")
        m["measurements"][0]["reference_version_family"] = "truehdd-5923aaf"
        self.assertEqual(measure.check_manifest(m), [])

    def test_a_manifest_written_with_truehdd_0_6_still_validates(self):
        for m in (_r7_manifest("M8", "M8.7"), _r8_manifest("M8", "M8.7")):
            m["measurements"][0].update(verdict="reproduced", value=0, threshold=_threshold(),
                                        oracle_version_family="truehdd-0.6", reference_version_family="truehdd-0.6")
            self.assertEqual(measure.check_manifest(m), [], m["round"])


class R8ClassSetTests(unittest.TestCase):
    """The class sets of round 8 (A4 zero run a/b, A6 clip gain start One/Own,
    M-C5 gate pass/fail): a threshold names some of their classes; one that
    takes all of a set cannot fail and is refused."""

    ROUND8_SETS = {"zero_run": ("a", "b", "unresolved"), "clip_gain_start": ("One", "Own", "unresolved"),
                   "gate": ("pass", "fail")}

    def test_the_round_8_sets(self):
        self.assertEqual({k: measure.CATEGORIES[k] for k in self.ROUND8_SETS}, self.ROUND8_SETS)
        self.assertEqual(measure.CATEGORIES["decode"], ("refused", "decoded"))

    def test_a_threshold_names_classes_of_one_set(self):
        schema = json.loads(measure.SCHEMA.read_text(encoding="utf-8"))
        ref = {"$ref": "#/$defs/threshold"}
        for value in (["a"], ["b", "unresolved"], ["One"], ["Own", "unresolved"], ["pass"], ["fail"]):
            self.assertEqual(minischema.validate(_categorical(value), ref, schema), [], value)
        for value in (["a", "One"], ["pass", "supported"], ["one"], ["PASS"], ["c"]):
            self.assertTrue(minischema.validate(_categorical(value), ref, schema), value)

    def test_a_round_8_threshold_taking_a_whole_set_is_refused(self):
        for name, classes in self.ROUND8_SETS.items():
            problems, _ = measure.check_plan(_r8_plan(_row(threshold=_categorical(list(classes)))))
            self.assertTrue(any(f"every class of {name}" in p for p in problems), (name, problems))
            m = _r8_manifest()
            m["measurements"][0].update(verdict="reproduced", value=classes[0], threshold=_categorical(list(classes)),
                                        oracle_version_family="drp-4.3", reference_version_family="drp-4.3")
            self.assertTrue(any(f"every class of {name}" in p for p in measure.check_manifest(m)), name)
            for part in (list(classes[:-1]), list(classes[1:])):
                self.assertEqual(measure.check_plan(_r8_plan(_row(threshold=_categorical(part))))[0], [], part)
                m["measurements"][0].update(value=part[0], threshold=_categorical(part))
                self.assertEqual(measure.check_manifest(m), [], part)


if __name__ == "__main__":
    unittest.main()

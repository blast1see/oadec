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
            measure.scenario_exes(self.LK, "M9.9")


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
                self.assertEqual(minischema.validate(m["threshold"], threshold, self.schema), [], m["id"])
                self.assertEqual(minischema.validate(m["comparable_to_legacy"], legacy, self.schema), [], m["id"])
                self.assertLessEqual(m["threshold"]["written_utc"], plan.get("amended_utc", plan["written_utc"]))
        self.assertEqual(sorted({i.split(".")[0] for i in ids}), ["M1", "M2", "M3", "M4"])
        self.assertEqual(len(ids), len(set(ids)))
        self.assertEqual(scrub.find_leaks(plan), [])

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


if __name__ == "__main__":
    unittest.main()

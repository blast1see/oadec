"""A tool that empties a folder between two runs empties one it made itself:
what already lies in the folder given with `--tmp` stays."""

from contextlib import redirect_stderr, redirect_stdout
import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock

import bench
import cov_regions
import damf_key_probe
import temp_folder


class TempFolders(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.root = Path(held.name)
        self.given = self.tmp = self.root / 'given'
        (self.given / 'films').mkdir(parents=True)
        (self.given / 'notes.txt').write_text('kept', encoding='utf-8')
        (self.given / 'out').write_text('kept too', encoding='utf-8')
        (self.given / 'films' / 'a.bin').write_bytes(b'film')
        self.before = self.held()
        self.stream = self.root / 'a.thd'
        self.stream.write_bytes(b'stream')
        self.written = []
        self.hold = False
        self.exits = []

    def held(self):
        return {str(p.relative_to(self.given)): p.read_bytes() if p.is_file() else None
                for p in self.given.rglob('*')}

    def write(self, out):
        """Stands for a decode: its folder is there, and empty."""
        out = Path(out)
        self.assertEqual(list(out.parent.iterdir()), [])
        out.write_bytes(b'decoded')
        self.assertNotIn(out.parent, [w.parent for w in self.written])
        if self.hold:
            # Windows does not remove a file that is open
            self.addCleanup(open(out, 'rb').close)
        # inside a folder of the tool's own, inside the one given
        self.assertEqual(out.parents[2], self.tmp)
        self.assertRegex(out.parents[1].name, '^oadec-(bench|cov)-')
        self.written.append(out)

    def bench(self, *args, fail=False):
        stream = {'kind': 'truehd-objects-16ch', 'alias': 'a', 'path': self.stream,
                  'seconds': 60.0, 'bytes': 6, 'sample_rate': 48000,
                  'presentations': [(3, 16)], 'objects': True}

        def measure(cmd):
            for flag in ('-o', '--output-path'):
                if flag in cmd and cmd[cmd.index(flag) + 1] != bench.os.devnull:
                    self.write(cmd[cmd.index(flag) + 1])
                    if fail:
                        raise KeyboardInterrupt
            return {'exit': self.exits.pop(0) if self.exits else 0, 'wall': 1.0, 'user': 1.0, 'kernel': 0.0, 'peak': 1 << 20}

        argv = ['bench.py', '--bin', sys.executable, '--runs', '2', *args, str(self.stream)]
        with mock.patch.object(bench, 'select', return_value=[stream]), \
                mock.patch.object(bench, 'measure', measure), \
                mock.patch.object(bench, 'binary', return_value={}), \
                mock.patch.object(bench.shutil, 'which', return_value='tool'), \
                mock.patch.object(sys, 'argv', argv), \
                redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            return bench.main()

    def test_bench_keeps_what_the_folder_holds(self):
        self.assertEqual(self.bench('--refs', '--tmp', str(self.given)), 0)
        self.assertEqual(len(self.written), 6)
        self.assertEqual(self.held(), self.before)

    def test_bench_compare_keeps_what_the_folder_holds(self):
        code = self.bench('--compare', sys.executable, sys.executable, '--tmp', str(self.given))
        self.assertEqual(code, 0)
        self.assertEqual(len(self.written), 12)
        self.assertEqual(self.held(), self.before)

    def test_a_bench_run_cut_short_keeps_what_the_folder_holds(self):
        with self.assertRaises(KeyboardInterrupt):
            self.bench('--tmp', str(self.given), fail=True)
        self.assertEqual(self.held(), self.before)

    def test_bench_makes_the_folder_when_it_is_not_there(self):
        self.tmp = self.root / 'new' / 'one'
        self.assertEqual(self.bench('--tmp', str(self.tmp)), 0)
        self.assertTrue(self.written)
        self.assertEqual(list(self.tmp.iterdir()), [])

    def test_bench_without_a_folder_uses_the_system_one(self):
        self.tmp = self.root / 'system'
        self.tmp.mkdir()
        with mock.patch.object(tempfile, 'tempdir', str(self.tmp)):
            for args in ((), ('--tmp', '')):
                self.assertEqual(self.bench(*args), 0)
        self.assertEqual(len(self.written), 8)
        self.assertEqual(list(self.tmp.iterdir()), [])

    def test_a_file_held_open_is_not_in_the_way_of_the_next_run(self):
        self.hold = True
        self.assertEqual(self.bench('--refs', '--tmp', str(self.given)), 0)
        self.assertEqual(len(self.written), 6)
        self.written.clear()
        self.assertEqual(self.cover(), 0)
        self.assertGreater(len(self.written), 1)

    def test_a_run_that_fails_after_the_first_is_reported(self):
        self.exits = [0, 0, 0, 0, 0, 0, 0, 1]
        self.assertEqual(self.bench('--tmp', str(self.given)), 1)
        self.assertEqual(self.exits, [])

    def test_a_reference_run_that_fails_after_the_first_is_reported(self):
        # 10 runs of our own, 2 of each reference; 4 and 7 are faults of a stream only of ours
        for code in (4, 7):
            for exits, want in (([0] * 11 + [code], 1), ([0] * 9 + [code], 0)):
                with self.subTest(code=code, want=want):
                    self.exits = list(exits)
                    self.assertEqual(self.bench('--refs', '--tmp', str(self.given)), want)
                    self.assertEqual(self.exits, [])

    def test_a_row_shows_a_run_that_was_not_like_the_first(self):
        run = {'wall': 1.0, 'user': 1.0, 'kernel': 0.0, 'peak': 0}
        for exits, want in (((0, 0), 0), ((0, 7), 7), ((4, 0), 4), ((0, 7, 1), 1), ((7, 2), 2)):
            with self.subTest(exits):
                rows = [{'exit': code, **run} for code in exits]
                self.assertEqual(bench.summarise(rows, 60.0)['exit'], want)

    def test_the_processor_is_read_from_a_file_that_is_closed(self):
        info = io.StringIO('processor\t: 0\nmodel name\t: A 1 : x\nmodel name\t: B\n')
        system = types.SimpleNamespace(name='posix', cpu_count=lambda: 4,
                                       path=types.SimpleNamespace(exists=lambda _: True))
        with mock.patch.object(bench, 'os', system), \
                mock.patch.object(bench, 'open', lambda *_, **__: info, create=True):
            self.assertEqual(bench.machine()['processor'], 'A 1 : x')
        self.assertTrue(info.closed)

    def test_a_run_has_its_own_folder_however_the_path_is_written(self):
        with temp_folder.own('oadec-bench-', self.given) as made:
            for folder in (made, str(made), str(made) + os.sep, made.as_posix(),
                           os.path.join(made, '.'), os.path.join(made, 'x', '..')):
                with self.subTest(folder), \
                        temp_folder.fresh(['x', str(made / 'out')], folder) as cmd:
                    self.assertEqual(Path(cmd[1]).parents[1], made)
                    self.assertTrue(Path(cmd[1]).parent.is_dir())
        self.assertEqual(self.held(), self.before)

    def test_a_folder_the_tool_did_not_make_is_refused(self):
        with temp_folder.own('oadec-bench-', self.given) as gone:
            with temp_folder.fresh(['x', str(gone / 'out')], gone) as cmd:
                self.assertEqual(Path(cmd[1]).parents[1], gone)
        for folder in (self.given, str(self.given), Path(self.root.anchor), gone, gone.parent):
            with self.subTest(folder), mock.patch.object(tempfile, 'mkdtemp') as made:
                with self.assertRaises(ValueError):
                    with temp_folder.fresh(['x'], folder):
                        self.fail('a folder of another was taken')
                made.assert_not_called()
        self.assertEqual(self.held(), self.before)

    def test_coverage_reports_a_command_that_failed(self):
        self.assertEqual(self.cover(), 0)
        self.assertEqual(self.cover(code=101), 1)

    def cover(self, fail=False, code=0):
        def ran(cmd, **_):
            if '-o' in cmd and cmd[cmd.index('-o') + 1] != cov_regions.os.devnull:
                self.write(cmd[cmd.index('-o') + 1])
                if fail:
                    raise KeyboardInterrupt
            ours = 'cargo' not in cmd[0]
            return subprocess.CompletedProcess(cmd, code if ours else 0, stdout='', stderr='')

        argv = ['cov_regions.py', 'run', '--lcov', str(self.root / 'x.lcov'),
                '--tmp', str(self.tmp), str(self.stream)]
        with mock.patch.object(cov_regions.subprocess, 'run', ran), \
                mock.patch.object(sys, 'argv', argv), redirect_stdout(io.StringIO()):
            return cov_regions.main()

    def test_coverage_keeps_what_the_folder_holds(self):
        self.cover()
        self.assertTrue(self.written)
        self.assertEqual(self.held(), self.before)

    def test_a_coverage_run_cut_short_keeps_what_the_folder_holds(self):
        with self.assertRaises(KeyboardInterrupt):
            self.cover(fail=True)
        self.assertEqual(self.held(), self.before)

    def test_coverage_makes_the_folder_when_it_is_not_there(self):
        self.tmp = self.root / 'new' / 'one'
        self.cover()
        self.assertTrue(self.written)
        self.assertEqual(list(self.tmp.iterdir()), [])

    def test_a_variant_of_the_probe_is_a_folder_inside_the_one_given(self):
        for name in ('', '.', '..', '../given', 'films/', str(self.given)):
            with self.subTest(name), self.assertRaises(SystemExit):
                damf_key_probe.probe(self.root, 'x', self.given / 'films', {'name': name}, '', '')
            self.assertEqual(self.held(), self.before)


if __name__ == '__main__':
    unittest.main()

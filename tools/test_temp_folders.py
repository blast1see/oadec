"""A tool that empties a folder between two runs empties one it made itself:
what already lies in the folder given with `--tmp` stays."""

from contextlib import redirect_stderr, redirect_stdout
import io
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import bench
import cov_regions


class TempFolders(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.root = Path(held.name)
        self.given = self.root / 'given'
        (self.given / 'films').mkdir(parents=True)
        (self.given / 'notes.txt').write_text('kept', encoding='utf-8')
        (self.given / 'out').write_text('kept too', encoding='utf-8')
        (self.given / 'films' / 'a.bin').write_bytes(b'film')
        self.before = self.held()
        self.stream = self.root / 'a.thd'
        self.stream.write_bytes(b'stream')
        self.written = []

    def held(self):
        return {str(p.relative_to(self.given)): p.read_bytes() if p.is_file() else None
                for p in self.given.rglob('*')}

    def write(self, out):
        """Stands for a decode: its folder is there, and empty."""
        out = Path(out)
        self.assertEqual(list(out.parent.iterdir()), [])
        out.write_bytes(b'decoded')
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
            return {'exit': 0, 'wall': 1.0, 'user': 1.0, 'kernel': 0.0, 'peak': 1 << 20}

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
        self.assertEqual(self.held(), self.before)

    def test_a_bench_run_cut_short_keeps_what_the_folder_holds(self):
        with self.assertRaises(KeyboardInterrupt):
            self.bench('--tmp', str(self.given), fail=True)
        self.assertEqual({k: v for k, v in self.held().items() if k in self.before}, self.before)

    def test_bench_makes_the_folder_when_it_is_not_there(self):
        self.assertEqual(self.bench('--tmp', str(self.root / 'new' / 'one')), 0)
        self.assertEqual(list((self.root / 'new' / 'one').iterdir()), [])

    def test_coverage_keeps_what_the_folder_holds(self):
        def ran(cmd, **_):
            if '-o' in cmd and cmd[cmd.index('-o') + 1] != cov_regions.os.devnull:
                self.write(cmd[cmd.index('-o') + 1])
            return subprocess.CompletedProcess(cmd, 0, stdout='', stderr='')

        argv = ['cov_regions.py', 'run', '--lcov', str(self.root / 'x.lcov'),
                '--tmp', str(self.given), str(self.stream)]
        with mock.patch.object(cov_regions.subprocess, 'run', ran), \
                mock.patch.object(sys, 'argv', argv), redirect_stdout(io.StringIO()):
            cov_regions.main()
        self.assertTrue(self.written)
        self.assertEqual(self.held(), self.before)


if __name__ == '__main__':
    unittest.main()

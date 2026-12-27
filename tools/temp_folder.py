"""Where a tool puts output it does not keep.

A folder given with `--tmp` may hold files of the user's, so a tool never
empties it: it makes one of its own inside, and removes only that."""

import contextlib
import os
import shutil
import tempfile
from pathlib import Path

# the folders `own` made that are still there
_made = set()


@contextlib.contextmanager
def own(prefix, given=None):
    """A folder of the caller's own inside `given`, or inside the system's
    temporary folder, gone at the end however the block ends."""
    if given:
        os.makedirs(given, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=prefix, dir=given or None,
                                     ignore_cleanup_errors=True) as folder:
        _made.add(Path(folder))
        try:
            yield Path(folder)
        finally:
            _made.discard(Path(folder))


@contextlib.contextmanager
def fresh(cmd, folder):
    """`cmd` with what it writes to `folder` put in a new folder inside it.

    A new one for every run: a file of the last run that another program still
    holds open cannot be removed, and would be in the way of the next. `folder`
    is one `own` made: any other may be the user's, and is refused."""
    folder = Path(os.path.normpath(folder))
    if folder not in _made:
        raise ValueError(f'{folder} is not a folder this tool made')
    run = tempfile.mkdtemp(dir=folder)
    start = str(folder) + os.sep
    try:
        yield [os.path.join(run, a[len(start):]) if a.startswith(start) else a for a in cmd]
    finally:
        shutil.rmtree(run, ignore_errors=True)

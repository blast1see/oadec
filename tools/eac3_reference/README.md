# A second reading of AC-3 and E-AC-3, stage by stage

`reference.py` works out the stages of an AC-3 or E-AC-3 decode one at a time,
from what a stream says to what the standard makes of it: exponents, bit
allocation, mantissas, rematrixing, standard coupling, spectral extension and
the inverse transform. The decoder in `crates/oadec-eac3` is held to it.

## Where it comes from

It was written from the text of ETSI TS 102 366 V1.4.1 alone, by a language
model in a session of its own. That session had the standard and the assignment
and opened neither this repository, nor another decoder, nor the network; its
log was read through for that. The files were frozen, with their checksums,
before the first comparison with the decoder. ATSC A/52:2018 was
used for one thing, the comparison of the printed tables (`TABLES.md`).

| File | |
|---|---|
| `reference.py`, `tables.py` | the stages, and the tables they read |
| `make_vectors.py` | writes the full set of cases, 2 140 of them, into `vectors/` |
| `verify_vectors.py` | replays them, and checks which fields and rows they take |
| `test_reference.py` | hand-worked values and numerical identities |
| `compare_tables.py`, `TABLES.md` | the tables against A/52:2018, and the outcome |
| `DOUBTS.md` | where the text can be read in more than one way |
| `frames.py` | writes syncframes of one or two blocks around given fields |
| `select_vectors.py`, `selection.txt` | what the decoder's tests read |

Those down to `DOUBTS.md` are the author's and are as they were frozen, but for
line ends and the first lines of `reference.py`. `frames.py` and
`select_vectors.py` were written afterwards, by someone who knew the decoder:
they put cases together, and every expected value is the reference's.

## Running it

Python 3 and NumPy, in this directory:

    python -I -B test_reference.py
    python -I -B select_vectors.py --check

The second says whether `selection.txt` is what the reference gives, but for the
last bits of the transform, which are the C library's. The decoder's tests in
`crates/oadec-eac3/src/reference_tests.rs` read that file. `make_vectors.py` writes some 20 MB into
`vectors/`, which is not kept here, and `verify_vectors.py` reads it.
`compare_tables.py` needs `pdftotext` and the two standards, which are not here
either.

## Two readings that are not the default

`DOUBTS.md` has the author's choices, and each other reading behind a keyword.
For two the decoder takes the other one, because streams have settled it:

- `additive_snr`: the offset of clause 6.2.2.1 is the coarse part shifted, and
  then the fine part added. As C would read the line it is a shift by both. The
  two gave other pointers for each of 5 296 allocations looked at in real
  frames with a fine offset, and the decoder, which takes the first, read every
  one of the 162 147 frames in 80 files.
- `absolute_default`: the default coupling band structure is indexed by the
  number of the coupling sub-band, not by its place in the coupled range. In
  11 980 of those frames the second gives another number of bands, and so of
  coordinates to read.

`selection.txt` has these two.

## Calling it

A line of a vector file is one call: the fields of `in` are the keyword
arguments. Bin ranges have their last bin in them. Values are exact fractions
up to the transform and the extension, which are binary64. A default coupling
or extension band structure is asked for by leaving the list out. The caller
says which fields are in force, hands over the history a stage needs, and
supplies the noise: the reference draws none.

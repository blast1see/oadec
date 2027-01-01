# A second reading of AC-3 and E-AC-3, stage by stage

`reference.py` works out the stages of an AC-3 or E-AC-3 decode one at a time,
from what a stream says to what the standard makes of it: exponents, bit
allocation, mantissas, rematrixing, standard coupling, spectral extension and
the inverse transform. `hybrid/aht.py` does the same for the adaptive hybrid
transform of E-AC-3. The decoder in `crates/oadec-eac3` is held to both.

## Where it comes from

It was written from the text of ETSI TS 102 366 V1.4.1 alone, by a language
model in a session of its own. That session had the standard and the assignment
and opened neither this repository, nor another decoder, nor the network; its
log was read through for that. The files were frozen, with their checksums,
before the first comparison with the decoder. ATSC A/52:2018 was
used for one thing, the comparison of the printed tables (`TABLES.md`).

The files in `hybrid/` came about in the same way, a round later: a session of
its own was given the standard, the assignment and the frozen `reference.py`,
which `aht.py` calls for the allocation and the ordinary mantissas, and was to
open nothing else. They were frozen before anything was compared.

| File | |
|---|---|
| `reference.py`, `tables.py` | the stages, and the tables they read |
| `make_vectors.py` | writes the full set of cases, 2 140 of them, into `vectors/` |
| `verify_vectors.py` | replays them, and checks which fields and rows they take |
| `test_reference.py` | hand-worked values and numerical identities |
| `compare_tables.py`, `TABLES.md` | the tables against A/52:2018, and the outcome |
| `DOUBTS.md` | where the text can be read in more than one way |
| `hybrid/aht.py`, `hybrid/vq.txt` | the hybrid transform, and the vectors of clause E.3 |
| `hybrid/make_vectors.py`, `hybrid/test_aht.py` | its 1 491 cases, and its tests, which replay them |
| `hybrid/extract_vq.py` | takes the vectors out of the text of the standard, and checks the digits against the pages |
| `hybrid/compare_tables.py`, `hybrid/TABLES.md`, `hybrid/DOUBTS.md` | as above |
| `frames.py` | writes syncframes of one, two or six blocks around given fields |
| `select_vectors.py`, `selection.txt` | what the decoder's tests read |

Those down to `hybrid/DOUBTS.md` are the author's and are as they were frozen,
but for line ends, the first lines of `reference.py` and `aht.py`, the place
where the second looks for the first, and one path in `hybrid/DOUBTS.md`. `frames.py` and
`select_vectors.py` were written afterwards, by someone who knew the decoder:
they put cases together, and every expected value is the reference's. In the
frames with the hybrid transform it is cut to the bits the decoder says it holds
(`docs/eac3.md`), and the script writes nothing where that moves a value further
than those cuts can.

## Running it

Python 3 and NumPy, in this directory:

    python -I -B test_reference.py
    python -I -B select_vectors.py --check
    python -I -B hybrid/make_vectors.py
    python -I -B hybrid/test_aht.py

The second says whether `selection.txt` is what the reference gives, but for the
last bits of the transform, which are the C library's. The decoder's tests in
`crates/oadec-eac3/src/reference_tests.rs` read that file. `make_vectors.py` writes some 20 MB into
`vectors/`, which is not kept here, and `verify_vectors.py` reads it.
`hybrid/make_vectors.py` writes 8 MB into `hybrid/vectors/`, which
`hybrid/test_aht.py` reads.
The `compare_tables.py` of either and `extract_vq.py` need `pdftotext`, the last
`pdftoppm` too, and the standards, which are not here either.

## Readings that are not the default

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

For the hybrid transform the decoder has the author's defaults but for
`additive_snr` and two more. By `dither_after`, measured on Dolby's decoder, a
coefficient without bits gets its dither behind the transform across the blocks
and not in front of it; `selection.txt` has the frames that way. By
`full_negative` the lowest code of the plain quantizer, which the standard gives
no value, gets what the formula of the others gives.

## Calling it

A line of a vector file is one call: the fields of `in` are the keyword
arguments. Bin ranges have their last bin in them. Values are exact fractions
up to the transform and the extension, which are binary64. A default coupling
or extension band structure is asked for by leaving the list out. The caller
says which fields are in force, hands over the history a stage needs, and
supplies the noise: the reference draws none.

# TrueHD as `oadec` reads it

Notes in our own words on the parts of the format the code relies on, with the
evidence that pinned each convention. There is no public TrueHD specification;
the syntax was re-derived from the public decoders (FFmpeg `mlpdec.c`, LGPL;
`truehdd`, Apache-2.0), the Dolby high-level bitstream description and the AES
paper on MLP, and then checked against real discs. Where two sources disagree,
the real streams decide.

## Framing

* An access unit (AU) starts with `check_nibble:4`, `access_unit_length:12` (in
  16-bit words, header included) and `input_timing:16`. The nibble makes the XOR
  of the header and directory bytes, folded to four bits, equal `0xF`.
* A major sync (`0xF8726FBA`) may follow; it ends with a CRC-16 (polynomial
  `0x002D`, shift-then-XOR register from 0) over everything before it.
* The DVD-Audio form (`0xF8726FBB`, FBB) has no extension: its major sync is
  always 28 bytes, the same CRC-16 over the first 26 at bytes 26-27. Three
  DVD-Audio streams verify this way at that offset and no other, one written by
  Meridian's own encoder (evidence
  `docs/audit/evidence/verification-upgrade-2026-11/01-fbb-major-sync-crc.json`).
  The first major sync that verifies, of either form, decides which the stream
  is (see *FBB (DVD-Audio)* below). Once the extractor has locked onto a
  stream, only that stream's pattern opens a major sync; the other pattern is
  data like any other byte, so damage that leaves it at the start of a unit is
  judged by the unit's parity and recovered from by a resync.
* One directory entry per substream: `extra_word:1, restart_nonexistent:1,
  crc_present:1, reserved:1, end_ptr:12` (words from the start of the segments),
  plus `drc_gain_update s9, drc_time_update:3, reserved:4` when `extra_word`.
* Segments follow in order; the block of extra data (Evolution frames with the
  Object Audio Metadata) sits after the last segment with its own header nibble
  and parity byte.
* The major sync's `audio_sampling_frequency_1` gives the rate: codes 0-2 are
  48/96/192 kHz and codes 8-10 are 44,1/88,2/176,4 kHz. An access unit holds
  `40 * (fs / 44100)` samples with the division truncated, so the count is 40,
  80 or 160 and **cannot identify the rate**: each count belongs to two rates,
  one from each family. That is why a configuration change is checked against
  the rate itself and not against the count -- otherwise a stream can cross
  between the families mid-file, decode correctly, and be written out with the
  wrong rate on its header. Only 48 and 96 kHz have ever been read here: one
  track in 221 across a 525-file library is 96 kHz, and none is anything else.

## Substream segments

Blocks until `last_block_in_segment`, then 16-bit alignment, an optional
termination word (`0x348D3` in 18 bits, `zero_samples_indicated:1`, then either
`zero_samples:13` or `0x1234`), and with `crc_present` a parity byte and a CRC
byte. The segment ends exactly at the directory's end pointer.

* Parity byte = XOR of every segment byte before it, XOR `0xA9`.
* CRC byte = CRC-8, polynomial `0x63`, shift-then-XOR register starting at
  `0xA2`, fed with every segment byte before the parity byte **only**. Feeding
  the parity byte as well (an equally plausible reading of the other decoders)
  fails on every real segment; the data-only form passes on 24,232,208 segments
  of title-137.

## Restart header

`sync:14` (`0x31EA` with two MLP-style noise channels, `0x31EB` with the
dither table, `0x31EC` for the object presentation in substream 3; which
substream carries which is under *Substreams and presentations*),
`output_timing:16, min_chan:4, max_chan:4, max_matrix_chan:4,
dither_shift:4, dither_seed:23, max_shift:4, max_lsbs:5, max_bits:5, max_bits
(repeat):5, error_protect:1, lossless_check:8, hires_output_timing:1,
reserved:2, heavy_drc_present:1` (only meaningful with major-sync flag bit 13;
then `gain s9, time:3`, else 12 reserved bits), `ch_assign:6` per matrix
channel (a permutation), `crc:8` (polynomial `0x1D`, register from 0, over the
bits from the sync word to just before the CRC).

`info` says when the major sync announces a heavy dynamic range control and
how many restart headers of each substream carry an update of it (`Heavy
DRC:`; `heavy_drc_announced` and `heavy_drc_updates` in `--json`).

`max_bits` is the width of the samples behind the matrices and the output
shift, as two's complement numbers: `n` bits hold `-2^(n-1)` to `2^(n-1) - 1`,
and 0 bits hold nothing but 0. The description names the field and does not
say so; it was measured, in December 2026, on 206 621 sections of streams (44
whole ones, the first 250 MB of two more and 63 cuts of 21 titles, each
presentation counted by itself) and 251 of the fixtures. Not one sample needs
more bits than that reading gives, 95 % of the sections of the 44 streams need
every bit stated and the rest all but one, and the 1 782 sections that state 0
bits hold zeros alone. `verify --decode` and every decode count the access
units that go past it (`decode.max_bits`); a unit concealed with silence for a
damaged substream is not looked at. The samples in front of a restart header
that comes in a later block of an access unit are held to the header before
it.

The syntax of a block has room for a restart header in every one, and the
description asks for one in the first block of a segment whose directory entry
announces it. No stream met here has one in a later block. `oadec` reads it
there all the same: from that block on the noise comes from the seed it
states, and the samples before it keep what the header before it says.

A restart header is therefore an entry point. Applying one re-initialises the
substream: the channel assignment, the dither, the matrices and the FIR and IIR
histories of every channel, which is what carries audio state from one access
unit to the next. A decode that begins at an access unit carrying a major sync
and restart headers is thus not an approximation of a full decode from byte 0 --
it is the same samples. `oadec decode --start <seconds>` uses that: it swallows
access units until the requested time, begins at the first major sync at or
after it, and says which sample that was, because the snap forward can be as
long as one major sync interval. The sample is counted in the output of a
decode from the first unit, which drops a repeated unit. A test in
`crates/oadec-cli/tests/cli_truehd.rs`,
`a_decode_that_starts_inside_the_stream_is_the_tail_of_a_full_one`, holds it by
comparing the bytes. A start the stream never reaches is refused with the length
it actually has, rather than with the complaint for a file that carried no
stream at all.

How far the snap can be was measured, not assumed: across four titles and 56
starts, every one of them a byte-identical tail, the worst snap was 126, 123,
127 and 122 access units -- about 105 ms. It is bounded by the maximum major
sync interval `oadec info` reports as `max_major_sync_interval`, 128 in all four
streams, but the landing points are not on a fixed grid, because a cut clip's
sync points are irregular: title-137-head50m carries one at access unit 1 and
title-157-head20m at unit 18. Evidence:
`docs/audit/evidence/verification-2026-09-14/21-seek-corpus.json` and
`22-seek-grid.json`.

## Block header, matrices, filters, samples

A segment is a run of blocks. A block opens with `block_header_exists:1`.
When it is set, `restart_header_exists:1` follows, then the restart header if
that is set, then the block header: a run of fields, each behind a flag, and
the flag itself only in the stream while its guard bit is set.

| Guard bit | Flag, then the field |
|---|---|
| 0 | `guards:8`, the guard bits from here on |
| 7 | `block_size:9`, 8 to the samples of an access unit |
| 6 | the matrices (below) |
| 5 | `output_shift` s4 for each matrix channel |
| 4 | `quant_step_size:4` for each channel up to the last coded one |
| | for each coded channel, a flag and then its parameters: |
| 3 | the coefficients of filter A |
| 2 | the coefficients of filter B |
| 1 | `huff_offset` s15 |
| | `huff_type:2`, `huff_lsbs:5` (no flag: they close the parameters) |

A restart header leaves every guard bit set, a block size of 8, no matrix, no
output shift and no quantiser step, and for every channel no filter, an offset
of 0, no code book and `huff_lsbs` 24. A block says only what changes.

**A coefficient set** is `order:4`, at most 8 for filter A and 4 for filter B,
and 8 for the two of a channel together. A set of order 0 ends there. Otherwise
`coeff_q:4` (8 to 15, the fractional bits; the two filters of a channel carry
the same), `coeff_bits:5` (1 to 16), `coeff_shift:3` (bits and shift together
at most 16), and each coefficient in `coeff_bits` bits of two's complement, to
be shifted left by `coeff_shift`; -32768 is not a coefficient. Then
`new_states:1`, which only filter B may set, followed by `state_bits:4`,
`state_shift:4` and a state for each tap in `state_bits` bits, shifted left
by `state_shift` -- or nothing at all for a width of 0, which is a state of
noughts. The first state is the most recent.

**The block data** is, for each sample, the bypassed LSBs of each matrix that
sends them and then, for each coded channel, the code of its book and
`huff_lsbs - quant_step_size` further bits. The three books have one shape
(`crates/oadec-truehd/src/huffman.rs`): a leading `1` and two, one or no
bits for the values from 0 up; `00`, `n` noughts and a `1` for `-(n + 1)`;
`01`, `n` noughts and a `1` for `base + n`, the base 4, 2 or 1. No code is
longer than nine bits, so the books reach -7 to 10, 8 and 7. Without a book
there is no code and it counts as 0. The sample is

    ((code << lsb_bits) + lsbs + huff_offset - sign) << quant_step_size

where `sign` centres the range: `1 << (lsb_bits - 1)` without a book, and
with one `1 << (lsb_bits + 2 - huff_type)`; a shift that would be negative
makes it 0. With `error_protect` the data is preceded by `block_data_bits:16`
and followed by `block_header_crc:8`. No public source defines either. The
reading here, that the first counts the bits of the block data alone and the
second is a CRC-8 of the block header, is confirmed against Dolby's decoder
as a black box (*Protected blocks*, below). `last_block_in_segment:1`
closes the block.

**The matrices** of a `0x31EA` substream are `primitive_matrices:4` and then,
for each, `matrix_ch:4` (the channel it writes), `frac_bits:4` (0 to 14),
`lsb_bypass_used:1`, and a coefficient for each channel up to the last matrix
channel and for two noise channels after them: a flag, and behind a flag that
is set the coefficient in `frac_bits + 2` bits of two's complement, in units
of `2^-frac_bits`. A flag of 0 is a coefficient of 0. All the matrices are
sent again when any changes, and a restart header leaves none. A matrix with
`lsb_bypass_used` adds one bit to every sample of the block data, in front of
the codes of the channels: the matrices in order, a bit each.

A `0x31EB` substream has no noise channels and a `dither_scale:4` behind each
matrix. The syntax of `0x31EC` (`cf_mask`, `cf_shift_code`,
`lsb_bypass_bit_count`, delta coefficients) is documented inline in
`crates/oadec-truehd/src/matrix.rs`.

A segment of a `0x31EA` substream holds four blocks at most, one of the other
two kinds two (Dolby's description, 4.6); major syncs come eight access units
apart at least and 128 at most (2.5). `verify` warns on either.

The Huffman books are decoded through a 512-entry table per book. The
structural decoder (leading `1` → centre group, `00`/`01` → zero-run chains)
is kept as the `const fn` that builds the tables; replacing its data-dependent
branches by one lookup took the parser from 173× to 286× real time on a cached
excerpt, which is how badly the branch predictor fares on Huffman codes.

## Substreams and presentations

A stream has one to four substreams, and a presentation for each: two
channels, six, eight, and the objects. A substream codes a run of channels,
`min_chan` to `max_chan` of its restart header, and has matrices, output
shifts and a channel assignment of its own over every channel from 0 to its
`max_matrix_chan`. `substream_info` says which substreams a presentation
reads: two bits for the six-channel one from bit 2, three for the
eight-channel one from bit 4, and bit 7 with `extended_substream_info` for
the objects. A decoder of a presentation recorrelates the channels of every
substream the presentation reads and applies to them the matrices of the
presentation's own substream, and no others. The matrices of the substreams
under it play no part: they make the presentations of those substreams, out
of the same coded channels.

So a stream of two, four and two channels in three substreams codes eight
channels once. Its eight-channel presentation is the matrices of the third
substream over all eight, its six-channel one those of the second over the
first six, its two-channel one those of the first over the first two. An
encoder chooses the coded channels so that each set of matrices gives what
its presentation is to be.

A presentation without a substream of its own is the one under it: the
eight-channel presentation of a stream of two substreams reads those two and
is its six channels. `decode -p N` of such a copy writes its file all the
same, the bytes of the presentation it copies; `decode -p all` leaves it out
([`streaming.md`](streaming.md#every-presentation-in-one-pass)). Other
decoders differ here: truehdd 0.7.1 writes no file for a copy (round 10).

In a startup test, another player rejected the object presentation of a track
whose first OAMD arrived after the opening access unit, then opened it after
128 unmodified access units from later in the same track were prepended.
It rejected a second track's object presentation until the major-sync level
fields and header CRCs were updated, while oadec opened both original tracks.

At 96 kHz, [the OAMD clock](oamd.md#timing) counts 48 kHz samples within an
access unit whose first sample is already on the PCM clock.

A block of a substream states `quant_step_size` for every channel from 0 to
its `max_chan`, the ones under its own included, and its matrices are cut to
what it states for the channel they write, whatever the substream that codes
the channel states for it (*The step a substream states for a channel it
does not code*, below).

How encoders lay this out, counted over every block of 55 streams, 47 of
them from discs and Dolby's encoders and eight written by FFmpeg's
(`docs/audit/evidence/engine-round-2026-11/15-synthetic-substreams.json`):

| Substream | Restart sync | Channels it codes | Most matrices in force | Most blocks to a segment |
|---|---|---|---|---|
| 0 | `0x31EA` in all 55 | 0 to 1 in every TrueHD stream; up to 0 to 5 in the three DVD-Audio streams of more than two channels | 2 | 2 |
| 1 | `0x31EB` in 47 of 48; `0x31EA` in the one FFmpeg's TrueHD encoder wrote | 2 to 5 in 47; 0 to 5 in one, whose six-channel presentation reads it alone | 6 | 2 |
| 2 | `0x31EB` in all 43 | 6 to 7 in 33; 0 to 7 in ten, whose eight-channel presentation reads it alone | 8 | 2 |
| 3 | `0x31EC` in all 41 | 8 to 11, to 13 or to 15 | 16 | 2 |

In every one of them `max_chan` is `max_matrix_chan`, which is all FFmpeg's
decoder takes. The substreams of a unit restart together, never one without
the others. And where a substream states a step for a channel under its own
it states the one the substream that codes the channel has: no difference in
138 million blocks and channels.

### What the major sync says of a presentation

`format_info` has a two-bit modifier for each of the two-, six- and
eight-channel presentations and a one-bit type for the last two. No decode
depends on any of them: they say what the channels hold. The table that
reads a modifier is chosen by the channels of its presentation (Dolby,
section 4.2.2, Tables 4 to 9):

| The presentation | 00 | 01 | 10 | 11 |
|---|---|---|---|---|
| two channels; six channels that are exactly two; eight channels that are L and R alone | stereo | Lt/Rt | Lbin/Rbin | mono |
| six channels, three or more with Ls and Rs among them; eight channels, three or more whose only surrounds are Ls and Rs | not indicated | not Surround EX, Pro Logic IIx or Pro Logic IIz encoded | Surround EX or Pro Logic IIx encoded | Pro Logic IIz encoded |

With other channels the modifier has no meaning. The description does not
list which of the channels an eight-channel presentation can have count as
surrounds, so the second row is applied to it where the question does not
arise: when it holds nothing but L, R, C, LFE, Ls and Rs. A type of 0 is "a
standard loudspeaker layout", and 1 "has a reserved meaning".

`info` prints the three modifiers as coded, each with its meaning where it
has one (`Channel modifiers:`); `info --json` carries `format_info` field by
field and gives every presentation its `modifier` and `modifier_meaning`. An
FBB major sync has other fields in that place and none of these.

What encoders write, over the 51 FBA streams of the corpus and over the
first minute of 157 library tracks, which are counted apart because the
corpus holds heads of some of them (`tools/declared.py`,
`docs/audit/evidence/engine-round-2026-11/35-what-a-major-sync-declares.json`):

| Presentation | Its channels | Modifier | Corpus | Library |
|---|---|---|---|---|
| two channels | L R | 00, stereo | 43 | 146 |
| | | 01, Lt/Rt | 8 | 11 |
| six channels | L R | 00, stereo | 0 | 1 |
| | | 01, Lt/Rt | 3 | 0 |
| | L R C LFE Ls Rs | 00, not indicated | 1 | 0 |
| | | 01, not matrix encoded | 39 | 119 |
| | | 10, Surround EX or Pro Logic IIx encoded | 8 | 37 |
| eight channels | L R | 00, stereo | 0 | 1 |
| | | 01, Lt/Rt | 3 | 0 |
| | L R C LFE Ls Rs | 00, not indicated | 1 | 0 |
| | | 01, not matrix encoded | 4 | 16 |
| | L R C LFE Ls Rs Lb Rb | 00, which has no meaning there | 43 | 140 |

Every stream keeps one value in all its major syncs, and both types are 0 in
every major sync read. An eight-channel presentation with back channels
codes 00 in every stream and track, 43 and 140, which is what an encoder
writes into a field it has nothing to say with. The three streams that code
01 in all three modifiers are the stereo ones FFmpeg's TrueHD encoder wrote:
by the tables they call two plain tones Lt/Rt.

No decoder asked makes anything of these fields either. A copy of the
fixture with the modifiers 01, 10 and 11 and the type of six channels set in
every major sync decodes to the samples of the fixture here, in FFmpeg, in
`truehdd` and in the `dlbtruehddec` element of the Dolby Reference Player.

## Decoding

* Recorrelation: `pred = (Σ fir·hist + Σ iir·hist) >> coeff_q`, `out = residual
  + (pred & ~((1 << qss) − 1))`, IIR history takes `out − pred`. Histories
  reset at a restart header; IIR states are loaded from the coefficient set
  when it carries them. That the histories are empty after a restart header
  is something no real stream shows and a written one does: see *Streams
  written from a recipe* below.
* Rematrixing (18 fractional bits, `i64` accumulators): `0x31EA` feeds two noise
  samples per position from the 23-bit register `r`: the byte from bit 15 up
  and the byte from bit 7 up, each a signed number shifted left by
  `dither_shift`, after which `r` becomes `((r >> 7) ^ ((r >> 7) << 5) ^
  (r << 16)) & 0x7FFFFF`. A restart header states the register, and the first
  sample after it is drawn from what it states. `0x31EB` and `0x31EC` have no
  noise channels. At the start of each access unit they draw `2^k` dither
  values from the same register, `2^k` being the power of two that holds the
  samples of a unit, 64, 128 or 256: each is the entry of a 256-entry table
  that `r >> 15` names, after which `r` becomes `((r << 8) ^ (r >> 15) ^
  ((r >> 15) << 5)) & 0x7FFFFF`. A matrix whose `dither_scale` is not 0 adds
  to its sum, at sample `n` of the unit, the value at
  `((P − pmi)(2n + 1) + n) mod 2^k`, `P` being the matrices in force, shifted
  up by `11 + dither_scale`; a unit with a restart header draws from the
  register the header states. `0x31EC`
  adds `(Σ in·D >> 18) · n · ((65536 / spa) << 2)` and does `M += D` at the end
  of the access unit. Output: `((acc >> 18) & ~((1 << qss) − 1)) +
  bypassed_lsb`, `qss` being the step the substream of the matrix states for
  the channel, except that a matrix which sends a bypassed LSB is not cut to
  the step, in every kind of substream: `(acc >> 18) + bypassed_lsb` (*A
  bypassed bit over a quantiser step*, below).
* The 256-entry noise table is part of the format; it appears identically in
  FFmpeg (`noise_table`) and truehdd (`DITHER_LUT`); `oadec` carries it in
  `crates/oadec-truehd/src/dither.rs`.
* Remap: `out[ch_assign[ch]] = in[ch] << output_shift[ch]` (right shift for
  negative). Lossless check: XOR of `(out & 0xFFFFFF) << (ch & 7)` over every
  output of every access unit since the previous restart header, folded 32 → 8
  bits and compared with the next restart header's `lossless_check`.

Evidence (whole films, `oadec compare`): presentations 0, 1 and 2 of six
TrueHD streams with objects, 1 LFE and 11 to 15 objects each, are
sample-identical to FFmpeg; presentation 3 of one of them (12 channels) is
sample-identical to truehdd's CAF output, with every lossless check passing.
See `docs/evidence/`.

## Channel order

Output channels are produced in stream order (front pair, centre, LFE, side
pair, back pair, …). FFmpeg and WAVE files use the interchange order (back pair
before side pair); `ChannelLabel::interchange_order` gives the permutation, and
`oadec decode` writes it by default. FFmpeg's 5.1 output for a 7.1 stream needs
`-downmix "5.1(side)"`, because its 5.1 default uses back channels that are not
a subset of the stream's side layout. Dolby's decoder writes eight channels
in the interchange order as well, though its element lists the side pair
first; `oadec decode --order stream` writes the order of the stream.

## Blu-ray dumps that keep the AC-3 core in the same file

A Blu-ray TrueHD track carries two elementary streams in one PES: the MLP
access units and an AC-3 core for players that cannot decode TrueHD. A
demultiplexer that copies the payload without separating them writes a file
that is neither, and the extension usually still says `.thd`.

Such a file defeats every tool tried here. FFmpeg answers "Invalid data found
when processing input" and MediaInfo prints nothing. A TrueHD parser fares
little better: it locks on at each major sync, loses framing at the next core
frame and hunts for the next one, so it resynchronises tens of thousands of
times and throws away most of the stream.

They separate because each stream declares its own length: an AC-3 syncframe
in its header, a TrueHD access unit in its first two bytes. Walking the file
and taking whichever parses recovers both. `oadec thd-demux` does it. Measured
on a 4,99 GB dump of a 2:51:47 film: 12 368 306 access units and 322 092 core
frames, **no byte left over**.

Two traps worth naming:

- **A file that opens with the AC-3 sync word can still be TrueHD.** The core
  frame comes first in such a dump, so sniffing two bytes routes the file to
  the wrong decoder. `is_eac3` now looks for a TrueHD major sync with an
  access-unit chain behind it before it answers.
- **An access unit can open like a core frame.** `0B 77` states a length of
  5 870 bytes, and a directory behind it can read as the rest of an AC-3
  header. Which of the two such bytes are is settled by what proves itself: a
  core frame by its CRC, an access unit by its header and its segments, and
  either by the stream going on behind it with neither beginning inside. The
  header of a frame by itself proves nothing, of the bytes it opens or of
  those before it.

Almost any two bytes state a length, so a length alone does not make an access
unit. What does, and what tells one that is damaged from bytes that are none:

| Bytes | Where | Taken for |
|---|---|---|
| the header passes its check nibble and the major sync, if any, its CRC | behind a unit, and a unit follows, or neither stream begins inside | an access unit |
| the same, and it has a major sync, or every segment holds its parity and CRC | anywhere | an access unit: the stream begins here, or begins again |
| a check of the header or the major sync fails | behind a unit, and the length, or that of up to three more such units, leads to where the stream goes on, with neither stream beginning inside | a damaged access unit: **kept**, and counted as damaged |
| the header of a core frame, and its CRC words hold | anywhere | a core frame |
| the same, and they do not | the stream goes on behind it, at once or, behind a unit, after up to three damaged ones, with neither stream beginning inside | a damaged core frame: **kept** |
| anything else | | neither stream: **left out**, and its bytes counted |

What the segments hold is not asked of a unit whose header passes: damage
there is for the decoder to find. The stream goes on where a core frame whose
CRC words hold, a major sync, eight access units whose headers pass, or the
end of the file is; one damaged core frame among such units is passed over. The
end of the file does not make a core frame of bytes that stand behind stray
ones.
Until its first major sync a stream is read with what that major sync says; a
file in which none passes its CRC holds no access unit (exit 2).

Two cases follow from the lengths and cannot be otherwise. An access unit
whose length is damaged has no end: it is left out with its bytes counted, and
takes none of its neighbours along. And stray bytes between two units, whose
first two happen to state the exact distance to the next one, look like a
damaged unit in every respect: they are kept, and the count of damaged units
says so.

## Bit-exact against Dolby

The lossless check inside the format is self-validating, and `truehdd` is not
a Dolby decoder, so until now nothing said that this decoder agrees with
Dolby's. It does, exactly. Plex ships a licensed Dolby engine
(`EasyAudioEncoder`, driven through `Plex Transcoder -c:a truehd_eae`); on
`title-137-head50m.thd` decoded to the eight-channel presentation, oadec and that
engine agree on **all 40 606 400 samples**, zero lag, no sample different at
24 bits. See `docs/evidence/2026-09-09-b.md`.
- **The object presentation is bit-exact against Dolby at a dialogue
  normalisation of −31 dB.** Dolby's older TrueHD element refuses a raw
  elementary stream but takes the same audio in an MP4 (that of Reference
  Player 4.3.0 takes a raw one too, with `dlbtruehdparse
  align-major-sync=false`), and `out-ch-config=21` with `presentation=16` then
  writes the coded objects as PCM. Against that, title-137's twelve objects and
  title-171's sixteen come out identical, every sample: 60 909 600 and 30 720
  000 of them, worst difference zero. TrueHD invents nothing at decode time, so
  two correct decoders have nothing to differ about there; at any other
  dialogue normalisation Dolby's element applies the gain, with dither.
  `docs/dolby-tools.md` has the pipeline and `docs/evidence/2026-09-10.md` the
  numbers.

## Diagnostics

Every check `verify` makes is a rule in [`conformance-rules.md`](conformance-rules.md):
a stable name, a default severity, and the source the rule rests on. The
severity follows the source. A clause of Dolby's high-level description, a
measurement recorded under `docs/audit/evidence/`, or a clause of the ETSI
specifications for the metadata may fail a stream; a rule that only another
implementation states warns at most.

The dynamic range control fields are read and counted, and no rule judges
their values: `drc_start_up_gain` of the major sync, and `drc_gain_update`
and `drc_time_update` of the substream directory. The description gives
their syntax and no bound on them or on how they follow one another, and
Dolby-encoded discs carry values another checker warns of (truehdd 0.7.1:
a start-up gain against the first update, and a count of time updates)
with samples that decode alike in both (round 10).

A finding carries its place: the access unit (counted as `verify` counts them),
the byte offset, the substream, and for a segment that does not parse the bit
the reader stood at when it gave up -- the end of the last field it read. Time
is the unit index times the samples per unit, so it is nominal: a gap or a
branch earlier in the stream is not accounted for.

A damage region follows from how the format restarts. A substream is decoded
from its restart headers on, and a restart header re-initialises everything its
decoding carries, so a fault in a substream leaves it untrustworthy until that
substream's next restart header, and a presentation is damaged where any
substream it reads is. A fault in the access unit as a whole damages every
substream. Bytes the extractor passed over are lost, and the unit it found sync
again at carries a major sync and so is a clean entry point by itself. A fault
in the extra data damages the object metadata of that unit and none of the
audio. `crates/oadec-cli/tests/cli_rules.rs` checks the reading against the
decoder: a damaged and an undamaged copy decode identically outside the region,
and a presentation that reads no damaged substream decodes identically
everywhere.

## What a stream uses of the syntax

The parser reads every element the descriptions define. Which of them a
stream is coded with is a separate question, and `verify` answers it: the
`Coding tools:` line (`coverage` in `--json`, which `info --json` carries
too) names the prediction filters of either kind, each code book, quantiser
steps, output shifts, the matrix syntaxes and their options, heavy DRC, and
the rest of the list `oadec_truehd::Census::tools` holds. A tool is named when
the stream was coded with it, not when a field for it was present: a filter
of order zero is no filter.

`verify --census` reports the count the names are drawn from: how often each
element occurs and with which values, first for the major syncs and the unit
directories, then for each substream the stream carries (restart headers,
blocks, filters, entropy coding, matrices). With `--json` every counter is
listed, the ones at zero included, and a field of 32 values or fewer lists
them all; as text, one line a group, with the counters that are not zero.

Two kinds of count are kept and the name says which. A counter ending in
`_sent` counts the syntax: how often the element was transmitted. Every other
counts the state in force: the blocks, or the blocks times channels, coded
under each value. A filter sent once and kept for a film is one `fir_sent`
and millions of `fir_order`.

The census is what makes "no material carries it" a number. One stream says
what one encoder did with one programme; `tools/sweep.py` records the census
of every TrueHD track of a library and `tools/census.py` adds them up and
lists the counters that are zero in every one. It is also the order of work
for anything that would judge a reserved field: count how often real streams
set it first, give the rule a severity after.

`tools/cov_regions.py` asks the same question of the code instead of the
syntax. It sorts every line of the decoder by what reaches it: the unit tests
(a bitstream built by hand to reach it), the corpus (what an encoder writes),
both, or neither.

### The bits the description reserves

"Reserved bitfields are encoded as v(n) and should be ignored by parsers"
(Dolby, section 3.2). A major sync has four such fields, twelve bits of its
`flags` without a meaning, and two bits of its channel meaning; a restart
header has two bits, and thirteen more that mean something only when the
major sync announces a heavy dynamic range control.
`verify` says when one is set, at the access unit, as information:

| Rule | Fires on | The census counts it as |
|---|---|---|
| `sync.reserved_bits` | one of the sixteen reserved bits of a major sync; of the two of `format_info` that nothing reads; of the two before `extended_substream_info`; of the two low ones of `substream_info`; of those of `flags` without a meaning, bit 14 and bits 10 to 0 | `reserved_nonzero`, `format_info_reserved_nonzero`, `extended_substream_info_upper`, `substream_info_reserved_nonzero`, and bit by bit in `flag_bits` |
| `sync.channel_meaning_reserved` | one of the two reserved bits of the channel meaning | `channel_meaning_reserved` |
| `restart.reserved_bits` | one of the two bits after `hires_output_timing`; the bit of a heavy DRC the major sync does not announce; one of the twelve where its update would stand | `reserved_nonzero`, `unannounced_heavy_drc_bit`, `heavy_drc_unused_nonzero` of a restart header |

`flags` is sixteen bits, and Table 12 of the description gives two of them a
meaning: bit 15, a constant delay through the decoder buffer (*Decoder
buffer*), and bit 11, the restricted assignment of the eight-channel
presentation. It calls the rest reserved. Three of those are read here all
the same. Bit 12 says the extra data holds Evolution frames, and every
stream with objects sets it. Bit 13 announces a heavy dynamic range control;
no stream at hand sets it, and one is written with it under *Streams written
from a recipe*. Bit 14 marks the FBB syntax: every FBB major sync read has
it and no FBA one. What is left without a meaning is bits 10 to 0 and, in an
FBA major sync, bit 14. `truehdd` in its strict mode refuses a stream that
sets one of them, and says of bit 14 what is said here, that it marks the
syntax; FFmpeg and the Dolby decoder play it.

No real stream sets one. Of 71 916 major syncs and 282 184 restart headers
in the 55 streams of the corpus, and of 92 101 and 340 180 in the first
minute of 157 library tracks, not one has any of these bits set, so the
three rules have fired on nothing but the copies a test makes. The only bits
of `flags` set anywhere are 12, in 41 streams and 137 tracks, and 14 in the
four FBB streams. Two bits the
syntax calls reserved are no rule, because encoders set them all the time:
the reserved bit of a directory entry (in 47 of the 55 streams and in all
157 tracks, millions of entries) and `hires_output_timing` (the same
streams). A rule that fires on every stream says nothing of any. The
bit of the directory is not even the programme's: Dolby's encoder set it in
other access units each of the four times it encoded one master, and nothing
else of the stream differed but the check nibbles that go with it
(`docs/audit/evidence/engine-round-2026-11/54-scenes-through-the-encoders-and-back.json`).

Ignoring them was not what this decoder did everywhere. A test sets each bit
in the first access unit of the fixture and puts the checksums right; the
stream then differs from itself at its second major sync, in a reserved bit
and nothing else. Three of the nine copies were a change of configuration to
`verify` (exit 7), the ones with a bit of `format_info`, of the two before
`extended_substream_info` and of `substream_info`; and the last of them
stopped the decode at the second major sync, 5 000 samples into 96 000. The
`dlbtruehddec` element of the Dolby Reference Player and FFmpeg play all
nine as they play the fixture; `truehdd` stops at the same two fields a raw
comparison stops at. What lays the presentations out is now compared without
its reserved bits (`sync::substream_layout`), by the decoder, by the parser
state and by `verify`, and all nine copies decode to the samples of the
fixture with one finding each. The description is of the FBA syntax: the
byte of an FBB major sync is compared whole, and an FBB stream of the corpus
sets one of those two bits.

Measured: `audit/evidence/engine-round-2026-11/34-reserved-bits.json`; the
bits of `flags`, `35-what-a-major-sync-declares.json` beside it.

## Streams written from a recipe

An encoder chooses, and what no encoder chooses no stream carries. For that
part of the syntax `crates/oadec-synth` writes the streams: a recipe is a
layout, a plan that says what codes each block, and the samples, and
`oadec-synth write <recipe> <stream> [<pcm>]` gives the stream and the samples
a decoder has to give back for it. The samples are known before any decoder
has read a byte, the signals are integer arithmetic, and a recipe is the same
bytes on every machine.

The writer shares no code with the decoder: it holds the syntax and the
arithmetic of this page a second time, from the encoding side, and takes only
the CRC and parity primitives from `oadec-bits`. It still shares an author
and a reading of the format, so that the decoder gives back the samples of a
stream the writer wrote says little. What a recipe is worth is decided
outside the repository. `tools/synth_accept.py` puts every stream in front of
FFmpeg, `truehdd` and Dolby's own decoder (the `dlbtruehddec` element of the
Dolby Reference Player, on the stream wrapped in MP4), each run as a program
and judged by the bytes it writes, and records in
`crates/oadec-synth/specs/digests.tsv` the digest of each stream, the digest
of its samples, and which of the three gave those samples. A recipe is
recorded when two of them did. The tests of the crate hold the writer to the
record, so a change that alters a stream fails until the stream has been in
front of the decoders again; and they hold the decoder to the samples, `verify`
to finding nothing, and the census of each stream to the tools its recipe
says it carries.

The record now has 52 recipes and 66 presentations. The recipes cover one
to three substreams in the TrueHD syntax and one in the DVD-Audio syntax.
Under the channels: no filter and no
book, the three books, the offset at both ends of its range, `huff_lsbs` wider
than the samples need, filter A at every order and precision, filter B at
every order with and without a state, both filters on a channel in every
split of eight taps, coefficient shifts, quantiser steps with and without a
filter over them, one to four blocks to a unit with the coding changing
inside it, the six sampling rates, major syncs 8 and 128 units apart, digital
silence, full scale, and segments without their check bytes. Over the
channels: one to eight matrices at 0 to 14 fractional bits, a channel kept or
turned over, coefficients on the two noise channels with the register running
on or set anew at every restart header, the noise shifted, a bypassed bit, a
quantiser step under a matrix, output shifts of 1 to 7 bits up and 1 to 8
down, and the two channels sent to each other's output. In the headers: guard
bits sent again, cleared and given up, and the update of the heavy dynamic
range control. Over the first substream: a second that brings the channels
to six and a third that brings them to eight, laid out as encoders lay them
out, with two, six and eight matrices; the table of dither at every scale and
at the three lengths the sampling rates give it; the register of each
substream set by its own restart headers; a bypassed bit, quantiser steps,
output shifts and channel assignments in the upper substreams; blocks that do
not line up between the substreams; a second substream with noise channels
in place of the dither; and a second substream that states for a channel of
the first a step the first does not code it with. The recorded streams stop at
three substreams. The writer can also write a fourth, the object substream, with
matrices that do not move.

A stream of several substreams has a presentation for each, and only the
widest is free. Its samples are what the stream is written from, by undoing
the matrices of the top substream. The presentations under it are what their
own matrices make of the channels that leaves, and the writer works those out
forwards. That is the decoder's arithmetic written a second time by the same
hand, so it is worth what any expected value of the crate is worth before
other decoders have seen it: each presentation is put to the outside decoders
by itself and has a line of its own in the record. A matrix under the top is
never undone and may weigh the channel it writes by anything, as the matrices
of real downmixes do; in the top substream it has to keep its channel at 1 or
-1.

The November 2026 measurements (`docs/audit/evidence/engine-round-2026-11/10-synthetic-truehd.json`
for the first 26, `11-synthetic-matrices.json` for the 12 over the channels,
`12-probes.json` for the next three and the first probes,
`15-synthetic-substreams.json` for the 11 of several substreams) confirmed
all 65 presentations of the 51 recipes at the time with at least two
decoders, and 45 recipes with every decoder asked. The 11 of several substreams
are among those: FFmpeg, `truehdd` and Dolby's decoder each give all 25 of
their presentations. Until they were written nothing in the repository held
the dither of a `0x31EB` matrix to anything, only real streams in tests that
need media: of fifteen mutations of what a second and a third substream add
to the decoder, eight passed the suite, and the tests over the written
streams catch all fifteen. Dolby's decoder is not asked for the four recipes
in the DVD-Audio syntax. Each of the other six is a fact about one decoder:

| Recipe | The decoder that reads it otherwise | What it does |
|---|---|---|
| `silence` | Dolby's | no output: of 16 access units of ten bytes the parser element in front of the decoder hands on 7 |
| `blocks-four` | `truehdd` | refuses four blocks to a unit; it takes three |
| `filter-at-restart` | FFmpeg | keeps the filter histories across a restart header (below) |
| `matrix-noise-shifted` | `truehdd` | decodes to samples that fail its own lossless check: it reads the noise channels right at a shift of 0 and not at any other |
| `output-shift-down` | FFmpeg | takes an output shift below nought for none, and says it has not implemented it |
| `heavy-drc` | `truehdd` | refuses bit 13 of the major sync's `flags` as reserved |

### The filter histories after a restart header

A restart header is an entry point: a decoder that starts there has nothing
before it. Whether a decoder that was already running keeps its filter
histories across one is not something a real stream can say. Of 282,022
restart headers in 46 real streams, every one sits in a block of eight samples
in which no channel has a filter, and those eight samples fill both
histories: a decoder that clears them at the header and one that keeps them
go on from the same state.

The recipe `filter-at-restart` has filters in force in the very block of the
restart header, after noise. `truehdd` and Dolby's decoder give its samples,
which are the ones a cleared history predicts. FFmpeg's decoder gives others
from the first sample after each restart header and reports the lossless
check of the section as failed: it keeps the histories. `oadec` clears them
(`SubstreamDecoder::restart`), which is now a measured reading and not only
the plausible one, and a mutation that keeps them is caught by this recipe
and by nothing that was in the suite before it.

Every other recipe codes the eight samples at a restart header as encoders
do, without a filter (`AtRestart::Unfiltered`), so that all three decoders
can judge what it is about.

### Substreams with an empty coded channel range

A restart with `min_chan = max_chan + 1` carries no channel residuals.
The substream still supplies block headers, matrices and any bypassed bits.
Its matrices act on channels decoded from the other substreams in the
presentation. A wider reversal or a matrix width that disagrees with the
declared presentation width is malformed. The empty range was investigated
following truehdd 0.7.0 and verified with the Dolby Reference Player.

### A bypassed bit over a quantiser step

A matrix writes its channel as the sum cut to the quantiser step of that
channel, and with `lsb_bypass_used` one bit from the stream is added. What
happens when a matrix has both, a step to cut to and a bit to add, is again
something no real stream says: of 242.8 million matrices in force in the
blocks of 55 streams, 1.8 million send a bypassed bit and 65 million write a
channel with a step, and none does both.

Streams were written that do both, and the decoders part over them. FFmpeg's
decoder and `truehdd` cut the sum and add the bit, `(sum & mask) + bit`.
Dolby's decoder gives the sum as it is with the bit added, `sum + bit`: on
four streams written to separate the two readings, with the bit clear and
with it set, with the step on one channel and on both, that reading gives
every one of its samples, 640 of 640 each time, and the other gives 33 to 39.
A second front end of Dolby's decoder, the engine Plex ships, gives the same
samples. With a step and no bypassed bit, and with a bypassed bit and no
step, all the decoders agree (`matrix-steps`, `matrix-bypass`).

`oadec` read it as the two public decoders do, which is where its reading
came from, and follows Dolby's decoder now: a matrix that sends a bypassed
bit is not cut. Over the corpus the change moves nothing, as it must with no
stream that has both; on the streams written under the old reading the
decoder gives what Dolby's gives, sample for sample, where it gave about half
before (`docs/audit/evidence/engine-round-2026-11/13-bypass-uncut.json`).

That was measured in a `0x31EA` substream first, the only kind the writer
wrote then. A `0x31EB` substream has the same flag, and once streams of two
substreams could be written it was asked the same: a matrix of the second
substream with a bypassed bit, over a channel with a step of 2, with dither
in its sum and without. Dolby's decoder gives `sum + bit` on all 960 samples
of both streams, and the cut sum only on the 240 and the 265 of them where
the two readings meet; its second front end gives the same samples; FFmpeg's
decoder and `truehdd` cut. Real streams are silent here too: 63,138 matrices
with a bypassed bit are in force in the blocks of the second substreams of
48 streams and none in the third, and not one writes a channel with a step.
So `oadec` leaves such a matrix uncut in both kinds
(`docs/audit/evidence/engine-round-2026-11/15-synthetic-substreams.json`).

In a `0x31EC` substream a matrix declares a count of bypassed bits. With
a positive count, the Dolby Reference Player adds the bypassed value to the
unmasked sum, including on samples where the bypassed value is zero. The
decoder follows the player. The investigation followed truehdd commit `c96106c`.

`verify --decode` says so when masking a bypassed `0x31EC` matrix sum would
change the output of that matrix. Its JSON report adds
`matrix_bypass_differences` with `substream`, `outputs` and `first_au` for
each affected substream. The count has one entry per matrix and sample,
before later matrices and output shifts: those can hide the difference in the
decoded PCM or spread it to more channels. It includes samples that are
decoded and not written. The substream and first access unit are zero-based. The note has no
effect on the verdict and appears only when a difference is observed during
decoding.

### The step a substream states for a channel it does not code

A block of a substream states `quant_step_size` for every channel from 0 to
`max_chan`. A matrix without bypassed bits is cut to the step of the channel it writes.
For a channel under the substream's own, two substreams state a step: the one
that codes the channel and the one whose matrix writes it. Every encoder
states the same in both, so no real stream says which of the two a decoder
cuts to.

The recipe `six-steps-apart` makes them differ. In half its units the first
substream codes the left channel with a step of 3 and the second states none
for it; in the other half the first codes it with none and the second states
3. A matrix of the second substream writes that channel. All three outside
decoders give the samples the stream was written from, which are cut to what
the second substream states and to nothing else. So does `oadec`, which
keeps its steps by substream and had read it that way without anything to
hold it to.

### Probes

A recipe keeps within what the format and its encoders do, and is a reference
because outside decoders gave its samples back. A probe is the other kind of
written stream (`oadec_synth::PROBES`, names beginning `probe-`): it steps
past a bound of the format, or into a field whose meaning is not public, to
see what a decoder does there. Nobody's agreement makes a probe right. What
the three outside decoders did with each is recorded in
`crates/oadec-synth/specs/probes.tsv`; what this decoder does is held by the
tests as what it does today.

| Probe | `verify` | FFmpeg | `truehdd` | Dolby's decoder |
|---|---|---|---|---|
| `probe-five-blocks`: five blocks to a unit, the bound being four | warns, `segment.block_count` | the samples | refuses (it takes three) | the samples |
| `probe-sync-every-four`, `probe-sync-every-unit`: major syncs closer than eight units | warns, `sync.major_sync_spacing` | the samples | refuses | the samples |
| `probe-nine-matrices` | nothing | refuses | the samples | refuses |
| `probe-protected`: `error_protect`, the size counting the block data alone, the check byte 0 | fails, `block.header_crc` | the samples, and a complaint about the size | the samples | refuses |
| `probe-protected-counting-itself`: the size counting its own 16 bits too | fails, `block.data_bits` and `block.header_crc` | the samples, no complaint | refuses | refuses |
| `probe-protected-checked-counting-itself`: the check byte right, the size counting its own 16 bits | fails, `block.data_bits` | the samples, no complaint | refuses | refuses |
| `probe-protected-header-struck`: every check byte made over its header with the fourth bit the other way, every other check right | fails, `block.header_crc` | the samples, and a complaint about the size | the samples | refuses |
| `probe-bypass-over-step`: a matrix with a bypassed bit over a quantiser step, written to Dolby's reading | nothing | other samples | refuses: its own lossless check fails | the samples |
| `probe-dither-bypass-over-step`: the same in a second substream, whose matrices have a table of dither | nothing | other samples of the six channels | refuses the six channels: its own lossless check fails | the samples |
| `probe-dither-three-blocks`: three blocks to a unit in a `0x31EB` substream, the bound being two | warns, `segment.block_count` | the samples | the samples | the samples |
| `probe-nine-matrices-over-eight`: nine matrices in a third substream | nothing | says it takes eight, and writes other samples of the eight channels | the samples | refuses the eight channels |

`oadec decode` writes the samples each probe was written from, at every
presentation, with the exit code of `verify`. The last three are streams of
several substreams, and what the table says of them is said of their widest
presentation; the ones under it have nothing of what the probe is about, and
all three outside decoders give their samples. Three things follow.

*Dolby's decoder is not strict where the description is.* It reads five
blocks to a segment of a `0x31EA` substream, three to one of a `0x31EB`
substream, and major syncs in every unit; the two rules stay warnings, which
is what they were set to before anything could show it.

*Nine matrices pass `verify` and Dolby's decoder refuses them*, in a first
substream and in a third alike. FFmpeg's decoder stops at eight too. A stream
that the format owner's decoder will not read should not come out of `verify`
without a word, and there is no rule for it yet. What the bound is on real
streams is counted now (*Substreams and presentations*): no first substream
has more than two matrices in force, no second more than six, no third more
than eight, and the object substream has up to sixteen.

### Protected blocks

A restart header with `error_protect` set makes every block of its substream
state `block_data_bits:16` in front of its data and `block_header_crc:8`
behind it. No real stream sets it (0 of the restart headers of 157 library
tracks), and no public source defines either field. The rule below is
confirmed against Dolby's decoder as a black box: streams `oadec-synth` writes
with it are accepted and decode bit-exact, and streams that break it, every
other check right, are refused or lose audio
(`docs/audit/evidence/round-4-2026-11/p4-block-header-crc.json`):

* `block_data_bits` counts the bits of the block data alone, from the end of
  the 16-bit field to the end of the last sample, as `truehdd` and this decoder
  read it. FFmpeg's decoder takes it to count its own 16 bits as well; Dolby's
  refuses such a stream even with every check byte right
  (`probe-protected-checked-counting-itself`).
* `block_header_crc` is a CRC-8 of the bits of the block header: polynomial
  `0x1D`, the register from `0xA2`, the bits most significant first, the
  register shifted and the bit XORed in after (the restart header's CRC with
  another start, `oadec_bits::CRC8_RESTART`). The header runs from the bit
  after the flags that say a block header and a restart header follow, and
  after the restart header when there is one, to the last bit before
  `block_data_bits`. A block without a header has the check `0xA2`. The flags,
  the restart header, `block_data_bits`, the samples and the byte itself are
  not under it.

Dolby's decoder gives the samples of `protected-checked` bit for bit, whose
blocks have headers of 16 to 36 bits, aligned and not, and blocks without
one; so do FFmpeg and `truehdd`, which do not look at the byte. It refuses
`probe-protected-header-struck`, where every other check of the stream is
right, and where the byte of a single block is wrong it drops audio from that
access unit to the next restart header, whether the block has a header or
not. A bit of the restart header struck and its CRC written again changes
nothing it gives: the restart header is not under the check.
`tools/crc8_reference.py` computes the check bit by bit, apart from the Rust
code, and agrees with every byte the writer puts down.

`verify` holds a protected block to both: `block.data_bits` and
`block.header_crc`, each an error. A stream without `error_protect` is not
touched by either. The damage region a wrong check opens runs to the next
restart header in a segment whose every check holds, and a segment with a
restart header and a wrong check is not one: with the check byte of the
restart block of unit 8 struck, Dolby's decoder gives other samples from
there and the right ones again only after the restart header of unit 16, and
the region is units 8 to 15, entered at 16.

## Decoder buffer

Dolby's high-level description (section 2.7) gives the model: an access unit
enters the decoder's buffer whole at its `input_timing`, and the data of a
frame leaves when the frame's output comes -- the `output_timing` of the
restart headers at a major sync, one frame later for each unit after it. The
encoder keeps the buffer from running over or under, holds the delay through
it, and keeps the delivery within the peak data rate; every decoder has at
least 120 000 bytes of buffer, and no unit is delivered faster than
18 Mbit/s.

What the description leaves open was measured against the verification report
Dolby's own TrueHD encoder prints for each stream it writes
(`docs/audit/evidence/verification-upgrade-2026-11/06-fifo-model.json`,
`tools/fifo_oracle.py`):

* a unit leaves one frame after its output time;
* the delay through the buffer is the output time less the input time;
* a substream's depth counts its segments; a decoder's depth counts the
  segments and directory entries of the substreams it reads, plus the header,
  major sync and extra data of every unit; the decoder of a copied
  presentation reads the substreams of the one it copies;
* a substream may fill 15 000 bytes for each channel its restart header spans,
  as the encoder's report states for every substream. On white noise, which
  leaves the buffer nothing to smooth, this is the bound the encoder fills to:
  one substream reaches 91 to 98 per cent of its allowance while no decoder
  comes past 94 per cent of 15 000 bytes a channel;
* a unit's delivery rate is its bits over the input interval to the next unit,
  and the peak is the first unit that reaches it.

On twelve encodes -- 48 and 96 kHz, one to four substreams, objects, a
rate-optimised encode, white noise up to 17.4 Mbit/s -- every figure of the
report comes out the same.
`verify` prints the peaks (`Buffer:`; `buffer` in `--json`) and judges the
bounds as warnings: delay over 75 ms or under one frame, a substream or the
stream over its allowance, delivery over the declared peak or over 18 Mbit/s.
On real material they fire only inside damage regions. `verify --trace-fifo
FILE` writes what every unit puts into the buffer and when, as CSV.

A major sync may say that the delay is one value "for the entire duration of
the audio bit stream" (`flags` bit 15; Dolby, Table 12). `verify` holds the
units that follow such a major sync to it, each against the unit before it,
until a major sync says otherwise (`buffer.latency_not_constant`, as
information), and `info` says that the stream says so (`Buffer delay:`;
`constant_delay_declared` in `--json`). The bit is read of an FBA major sync
alone, the syntax the description is of.

No stream sets the bit: not one of 71 916 major syncs in the 55 streams of
the corpus, nor of 92 101 in the first minute of 157 library tracks. So the
rule is measured on copies of fixtures, with the bit set and the checksums
put right, against a second reading of the timing fields that is not this
decoder's: `tools/delay_oracle.py` takes the `input_timing` of the units and
the `output_timing` of the restart headers from the CSV of `--trace-fifo`
and counts how often the delay changes. The fixture Dolby's encoder wrote
changes its delay 1 042 times in 2 400 units, 4 of them before its second
major sync; the rule fires 1 042 times with the bit in every major sync and
4 times with it in the first alone, at the units the count names. The
fixture FFmpeg's encoder wrote holds one frame throughout, and with the bit
set nothing is filed until one unit is moved a sample early, which is two
changes and two findings. Eight streams of the corpus keep one delay and
none says so: they are the eight FFmpeg's encoders wrote. In the library one
track of 157 does, over its first minute.

Information is as much as the bit bears. It moves no sample: FFmpeg and the
`dlbtruehddec` element of the Dolby Reference Player play the copies as they
play the fixture. `truehdd`, asked in its strict mode, refuses the copy at
the unit where the delay first changes ("FIFO 0 latency must be constant
when bit 15 of flags is set"), which is the unit this rule names first
(`docs/audit/evidence/engine-round-2026-11/35-what-a-major-sync-declares.json`).

## Seamless branches

A disc that branches seamlessly joins stretches encoded apart, and at a join
the timing of the stream jumps: the `input_timing` of the access units, the
`output_timing` of the restart headers, or both. The timing model
(`crates/oadec-truehd/src/timing.rs`) judges each jump by the advance -- the
output time less one frame less the input time -- before and after it, and by
the delivery rate across it. A jump that fails one of the four conditions
is `timing.invalid_branch`. Dolby's
high-level description has no clause on a join: section 2.7 gives the buffer
and a frame for each access unit, and says nothing of a jump.

A synthetic timing test checks that the previous access unit can fill the
branch delivery interval exactly and that one more word fails both the FIFO
duration and data-rate conditions.

Within a restart interval, take the previous wait from input to output, add
one access unit, and subtract the input timing interval. The check uses a
previous wait of at most 75 ms and an input interval below half the clock
range. A negative result means a non-restart unit arrived after its expected
output time. A nonnegative result shorter than one access unit can still
deliver the unit in time. For this second case the model checks the signed
delivery interval at the next restart against the previous unit's minimum
delivery duration. A shortfall in either case makes a same-rate jump invalid
when its output clock moves forward by whole units below half the clock range.
`verify` reports the first suspect unit and the shortfall in samples separately
from the four conditions. A join whose sound is intact can also fail this
way: the rule judges when the units arrive, not the samples they hold.

If the first late unit did not make the branch invalid, `timing.missed_output`
warns once about that unit when the next restart arrives or the stream ends.
A changed peak data rate at the restart suppresses that warning. A new sampling
rate starts the timing again and counts as an end here.

`timing.same_rate_jump` warns when the output clock jumps at a valid branch
without a change in peak data rate. Its magnitude is the forward reading of
the jump modulo 65536, in samples. Large jumps also show the backward reading.
A splice, repetition or missing units could account for the jump. The clocks
do not determine the cause. All 177 valid output timing jumps measured in 15
streams from one library changed the peak data rate. No known specification
forbids a join at the same peak data rate.

`verify --fail-on warning` fails on either warning. PCM decode, DAMF, ADM and
render deliveries report these warnings on stderr and JSON decode reports
carry them. The warnings alone leave their exit code unchanged. Metadata-only
object extraction reports an invalid branch, exit 7, but not these warnings;
use `oadec verify` for them. The lossless check at a
branch is skipped because the new restart's check word may cover samples from
the source segment's own history.

The timing checks can miss these losses:

- A loss of a whole number of turns of both clocks.
- A loss in the interval before a splice that changes the peak data rate.
- A loss shorter than the available wait in the final restart interval.

A jump that is not a valid branch, at which both clocks move on, the input
one by more than 75 ms (the longest interval the model lets two units of one
stretch arrive apart, so the units stopped arriving for that long) and the
output one forward, each by less than half its range, is also `timing.gap`
(round 11), a warning, with the output jump in samples as its magnitude:
the timeline the stream codes has a gap there that no access unit fills, as
where units were cut out of the stream between two major syncs. Both clocks
are 16 bits, and nothing wider in the stream says how far they went: the
unit count and the byte offset move on by one unit at a jump whichever way
it goes. Two clocks that go back D samples together read as two that move
on 65536 - D, and a stream laid after a part of itself does just that at a
valid branch (going back 40 000 samples at 48 kHz reads as a gap of 25 536,
532 ms). So a valid branch is not asked for a gap at all, units cut out
included; the rule names the reading forward where the jump is
`timing.invalid_branch` already. There the reading is no surer: two clocks
that went back together by the rest of their range read the same, and a
stream laid after a part of itself with its input timing moved does that at
an invalid branch. The message gives both readings, `a gap of N samples (X
ms), or the clocks went back 65536 - N samples (Y ms)`, and the magnitude is
N; which one is true takes a clock outside the elementary stream, such as
the timestamps of the container it came in. Two streams with clocks of
their own laid end to end, such as the parts of a programme delivered in
two pieces, can read as a gap too; N is then the difference of the two
clocks and not the length of missing sound. The invalid branch fails the
run under the default `--fail-on error` and under `--fail-on warning` alike,
so the exit code of a stream does not change with the rule. Half the range
of the clocks bounds what can be named: a gap of about 32 768 samples or
more reads as a clock that went back (the bound moves with the input clock
by the difference of the advances), which is about 683 ms at 48 kHz, 341 ms
at 96 kHz, 186 ms at 176.4 kHz and 171 ms at 192 kHz. A jump at a change of
the configuration is not judged (the timing model starts over there), so a
gap at one is not named either. The rule rests on section 2.7
alone, which gives each unit its time and says nothing of a gap between two
of them; what a decoder does in one is not written down. `timing.gap` only
reports: no decode adds silence on its account. With no bytes skipped
between them, this decoder gives the units on either side one after the
other, as it does at every jump. Where bytes were skipped there, a decode
under `--on-error conceal`, the default, fills the time they took with
silence if the clock and the bytes agree on it (*Damaged access units*,
below), whether the jump reads as a gap or not. The
output clock that goes back, or forward by half its range or more, is no gap
(an overlap, which branches where only the output time jumps are, or a jump
read the other way round); nor is a jump of the input clock alone, or one in
which it goes back. On the 127 reference streams the rule names nothing.

### What is missing from the stream

Where the output timing shows that access units are not there, the reports
of `verify` and `decode` say so, with the place and the length: the text of a decode and of `verify`
has a `missing:` line for each of the first 20 places, and `verify --json`
has the first 256 in `missing` and the number of all of them in
`missing_count`. The JSON report of a decode has both in
[`delivery.length`](exit-codes.md#the-state-of-a-delivery). The
reports of `emdf` and `oamd` do not have them. It is a report. No sample, verdict or exit code changes with
it, unless a decode is asked to fill (*Filling what is missing*, below). A
place has:

| Field | |
|---|---|
| `byte_offset` | the first byte of the access unit after it |
| `sample` | the first output sample after it, per channel, counted from the start of the run: under `--on-layout-change split` the files count on, one after the other; `null` in `verify`, which writes no output for a TrueHD stream |
| `samples` | how many samples per channel are missing: the shortest length the count allows, modulo 65 536 samples of the clock or 1 023 frame groups of the JOC counter; `null` where the stream does not settle it |
| `filled` | whether silence of that length was written in its place |
| `basis` | `output_timing`, `skipped_bytes`, or `joc_sequence_counter` in an [E-AC-3 stream](eac3.md#what-is-missing-from-the-stream) |

The output timing is in the restart headers alone, so units are missing
somewhere between the restart header before the place and the one at it. A
length is known where the output timing jumps forward by whole access units,
by less than half its range, at a jump that is not a valid seamless branch,
and the input timing does not jump with it or units arrive too late for it.
A long cut can leave a jump that passes for a valid branch: at 48 kHz one of
819 access units and more does. Where the units stopped arriving for more than
75 ms at one that has no restart header, or one there came after its output
time (`timing.missed_output`) and the peak data rate stays, no branch can be
there, and the place is told all the same; the verdict stays that of the jump.
Where both clocks jump, or the output timing jumps by half its range or more,
the length is not known: the clocks may as well have gone back. Where bytes
were skipped, the length is the one *Damaged access units* fills, below; it is
not known where nothing is filled, where the unit after them does not read,
or where the peak data rate changes there,
so that a branch was in those bytes whose own jump is in what was filled. A
branch at the same rate in them does not show, and its jump is in the length.

A length is the shortest reading. The clock counts modulo 65 536 samples, so a
cut may be any number of turns longer, and nothing in the stream says so.

Not told are units lost right before a restart header where the jump there
passes for a valid seamless branch, as it does where both clocks go on
together: by every condition there is it is one. A whole major sync interval
that is gone is such a loss. `timing.same_rate_jump` names the place with a
warning. Where the stream's data rate varies, a short cut there often breaks a
condition of a branch, and is told. A cut there that is longer than a turn of
the clock leaves a jump of no whole number of access units, which is taken for
two timelines that meet: it is not told either, though
`timing.invalid_branch` may name it.

Not told either are units lost right before a branch of the stream's own or a
change of the peak data rate, where the jump of the clock is the branch's,
units lost before the first or after the last restart header, and a loss that
the clocks do not show: one within a few access units of a whole number of
turns, so that the units seem to arrive in time. Any other cut of about a turn
is told, and with no length where the jump it leaves is no whole number of
units. A unit that was repeated is not missing. Where
two streams were joined with no valid branch, and their clocks happen to lie
whole access units apart, the difference is told as missing.

After a place that is not filled, the output goes on with the next unit, and
the object metadata of that unit stays on its samples: the sound after it is
the sound of the whole stream, that much earlier. A render with
`--render-timing player` updates its gains on
[a grid of 32 output samples](render.md#render-timing), on which the units after the place then lie elsewhere.

A decode gives every access unit its frame at a jump, valid or not, the unit
the jump is in included, and the output moves on one frame for each unit. The
one unit left out is a duplicate: a unit whose restart header restates the
output time of the one before and whose samples and substream segments repeat
it (*Several presentations in one pass*, below); `--keep-duplicates` keeps it.
No whole track of the 122 of one library has such a unit, and what Dolby's
decoder does with one was not measured.

Round 10 read eight whole library tracks with both this decoder and truehdd
0.7.1: 249 jumps, 247 of them valid branches, and in 108 of those the output
time jumps. At 84 of the 108 truehdd gives no samples for the unit the branch
is in, so its output runs one unit early from there on: five of the eight
tracks, three of them clean streams this decoder decodes with exit 0, come
out of truehdd 40 to 1 640 samples shorter than they code. The
`dlbtruehddec` element of the Dolby Reference Player, on a cut of 513 units
around one of the 84 branches, gives every unit as this decoder does: 20 520
samples, the branch unit included, and each unit this decoder's samples
under one constant gain, −4.000 dB, that the element applied with the
settings used. Where a jump is not a valid branch the Reference Player
leaves out units of its own
([`dolby-tools.md`](dolby-tools.md#the-length-of-a-truehd-decode-in-the-reference-player)).

An output clock that steps back at a valid branch says that sound is there
twice. Round 22 measured the 164 branches of six library tracks. At 49 of them
the clock goes back 40 samples, one access unit, and at 48 of the 49 the 40
samples after the join repeat the 40 before it to within -46 dB or better (the
other one lies in near silence). Of the 99 branches without a step 98 could be
measured, and none of them repeats any. The decode keeps both, as the Reference
Player kept every unit in the cut above, so the sound runs longer than its
clock: 1 200 samples, 25 ms, over the 30 branches of one film. The timestamps of
its Matroska file do not show it. At 16 branches the clock goes forward 40
samples, and there the sound moves on by as much against another track of the
same file.

## Disc formats

`verify` says whether the stream could go on a disc as it is (`Disc:`; `disc`
in `--json`): one row a format, and for a row that says no, the reason and the
source of the bound.

| Row | What it holds the stream to | Source |
|---|---|---|
| BD | the FBA syntax; 48, 96 or 192 kHz; at 192 kHz no presentation over six channels | Dolby's description, section 1, names FBA the Blu-ray syntax; BDA white paper, version 2.5, Figure 3-4 |
| HD DVD | at 176.4 and 192 kHz no presentation over two channels; an FBB stream with both its two- and its six-channel presentations | the verifier messages of Dolby's TrueHD encoder (secondary) |
| DVD-A | the FBB syntax; `flags` bit 14; at 176.4 and 192 kHz no presentation over two channels; delivery within 9.6 Mbit/s | Dolby's description, section 1; the verifier messages of Dolby's TrueHD encoder (secondary); 9.6 Mbit/s is the peak Meridian's own encoder declares for a 96 kHz six-channel stream (secondary) |

The BD and HD DVD rows also hold the stream to its delivery: a finding of the
buffer or rate rules above is a reason for both, since a stream Dolby's own
verifier would refuse goes on neither disc.

What the rows leave out, and why:

* Figure 3-4 gives eight channels at 48 and 96 kHz. The 8-channel presentation
  cannot have more, and the 16-channel object presentation came after the
  figure; Dolby's encoder marks its object streams valid for Blu-ray, and so
  does the row.
* Figure 3-4 caps a Dolby Lossless stream at 18.64 Mbit/s. On a disc that
  stream carries an AC-3 stream along with the TrueHD data, and the white paper
  does not say what the figure counts. Every TrueHD unit is held to 18 Mbit/s
  anyway (`rate.over_ceiling`, Dolby section 2.7), which is lower.
* The word length (16 to 24 bits on Blu-ray): an FBA stream does not declare
  it.
* The rates HD DVD takes are in no public source. At 44.1, 88.2 and 176.4 kHz
  its row says `unjudged`; at 48 and 96 kHz Dolby's encoder marks its streams
  valid for HD DVD, and its two-channel bound at 192 kHz says the rate itself
  is taken.
* DVD-Audio's own buffer -- the FIFO sizes of the DVD-Audio decoder -- is not
  modelled: the buffer model is the FBA one Dolby's encoder reports, and on an
  FBB stream only its delivery rate is read.

`verify --require-disc bd` (or `hddvd`, `dvda`, comma-separated) makes a row
part of the verdict: a required row that says no, or cannot judge, is one
finding under `disc.required`, an error, and the run exits 7 at the default
`--fail-on` and below it; `--fail-on fatal` passes it and the run exits 0 with
the finding reported.

The rows were held to Dolby's encoder, which prints a stream validity table for
every stream it writes, and to streams it will not write
(`docs/audit/evidence/verification-upgrade-2026-11/07-disc-formats.json`).

## Damaged access units

A decode writes every access unit, damaged or not, so the programme keeps its
length and what follows a fault stays where it belongs in time (`decode
--on-error conceal`, the default):

* An access unit that cannot be read, or whose segment fails its parity, CRC,
  end-pointer or sample-count check, is one access unit of silence. The
  substream it damaged is read again from its next restart header, and the
  presentation is silent until every one of its substreams has been -- the
  damage region `verify` reports, unit for unit. Nothing before the fault and
  nothing after the restart changes: a restart header re-initialises
  everything its substream's decoding carries. The lossless check word of a
  section that took silence is skipped, not failed.
* A stretch of the file the extractor passed over is filled with the silence
  it took. The output clock -- the `output_timing` of the restart header the
  stream resumes at, against the units before it -- gives its length modulo
  65 536 samples. The bytes passed over, at the stream's average unit size,
  have to put it well inside one wrap of that clock (under half, even if they
  underestimate it twice over) and agree with it within a factor of two. Bytes
  damaged where they lie do; bytes missing from the file do not, and such a
  gap is left as it is, the output that much shorter, and said.
* A change of configuration still ends the output where it happens (exit 7);
  the decoder can follow one (*A change of configuration*, below), and
  `decode --on-layout-change split` asks it to, writing what follows the
  change to a file of its own ([`streaming.md`](streaming.md#a-layout-that-changes)),
  and a fault before the first sample of output is still an error (exit 2).

The run says what it did -- `concealed N access units with silence (X ms) in
K regions; the first at ...`, `filled N gaps ...`, `left a gap ... unfilled:
why` -- and exits 7. `decode --on-error stop` is the behaviour before: the
decode ends at the first access unit it cannot read (exit 2), and a gap leaves
the output shorter. `compare` and `verify --decode` always stop, because both
are about the stream as it is.

Near the end of a file an access unit may state more bytes than are left. If
a whole unit with a sound major sync lies behind it, its length is damaged:
the stream is taken up again there, with a loss of sync and a gap as anywhere
else in the file. If none does, the file was cut inside that unit, and what is
left of it is trailing bytes. A major sync that states no substreams or more
than four is not one to begin at, whatever its CRC says.

What follows access units that are missing without a trace in the bytes is
found and guarded on its own (*After a loss*, below).

`decode --fill-missing` also fills units that no bytes were skipped for
(*Filling what is missing*, below). A place where bytes were skipped is filled
by the rule above alone, with that option or without it.

Dolby's own decoder -- the `dlbtruehddec` GStreamer element of the Dolby
Reference Player -- conceals differently. On a real stretch of 19 damaged
units it repeated the last good access unit 18 times, so what follows came
out one unit early, and its `plc` property changed nothing on TrueHD
(`docs/audit/evidence/verification-upgrade-2026-11/08-concealment.json`).
Repeating a 40-sample unit is a buzz at 1.2 kHz; silence is a gap the ear
reads as one.

## Filling what is missing

`decode --fill-missing` writes silence where access units, or the frame groups
of an E-AC-3 JOC stream, are not in the stream, so that the sound after the
place and its object metadata are where they were in time. It is off by
default, and a decode without it is the decode it was. It works for every
output of `decode`: samples, `-p all`, DAMF, ADM and `--render`, from a file
and from a pipe. The idea of an option that does this is truehdd's
(`--fill-gaps`, up to 75 ms); the rule here is another one.

The length a report gives is the shortest reading of a clock that turns
(*What is missing from the stream*, above). That is enough to tell of a place
and not to move everything after it. So a place is filled only where something
else in the stream bears the length out.

**In a TrueHD stream** that is the distance between the restart headers. A
place is filled where

* the output timing gives its length, and
* the access units read since the last restart header and the missing ones
  together are as many as the last undisturbed interval between two headers
  had, and that is 128 at the most.

Then no restart header went with the missing units, and a seamless branch,
which is at a restart header and nowhere else, has no part in the jump of the
clock. In the 127 reference streams 30 085 of 30 831 intervals are as long as
the one before, and the longest is 128 units, 107 ms at 48 kHz. So less than
that is filled in one place. A longer loss takes a restart header with it, and
a loss and a branch then look alike: it is told and not filled. Behind a branch
the first whole interval counts anew: the stream it leads to may have headers
at another distance.

**In an E-AC-3 stream** it is the JOC payloads beside the place. Nothing
branches there, but the counter is the only clock, so it has to bear itself
out. A place is filled where

* its length is known by the rule of
  [`eac3.md`](eac3.md#what-is-missing-from-the-stream): the two groups touch,
  byte to byte, have one JOC payload each, and the counter skips no more than
  half a turn, 511 groups;
* the counter followed on in the group before the place, and does in the group
  after the one behind it, so that one group out of its order moves nothing;
* every frame of these groups passes its checksums, and their JOC payloads
  read to the end;
* both sides are of one programme: the same sampling frequency, channels,
  `dialnorm` and JOC header.

A length that is not known is not guessed: where other bytes lie at the place,
or a group whose counter does not read, nothing is filled. In a stream of
several programmes a place is not filled where frames of another programme lie
between the groups beside it, or before the group after them that bears the
counter out: they do not touch then.

**All the silence together** is never longer than what was read of the stream
before it and the longest place there can be, 128 units or 511 groups. Both
lengths are numbers in the stream, and a few bytes could ask for hours. The
programmes of `--programme all` have one such limit between them: what was read
is that of all of them, and so is the silence, so that a place which a decode of
one programme alone fills can be left there, or the other way round. A place
that would go over that is left (`there would be more silence than sound`), and
a shorter one after it is filled again where there is room.

In a stream without JOC nothing counts the frames, and nothing is filled.
`verify --expected-seconds SECONDS` holds the length of an AC-3 or E-AC-3
stream against one that is known from elsewhere, such as the picture's: the
report has the difference (`expected_length` in `--json`, with
`short_by_samples`, at the last sampling frequency of a stream of several), and
the exit code does not change with it.

Each place is told in its `missing:` line, which ends in `filled with silence`
or in `not filled:` and the reason. The reports of a decode and its log have
the place in `missing`, with `filled`, and with the reason in `unfilled` where
it was left. A run that fills a place says how many
(`N gaps filled with silence`) and exits 7, as with every other silence a
decode puts in. A place that is left changes no exit code.

What the output holds there:

* The silence goes where the lack shows: before the frame group after the
  place, or before the next restart header. Between a missing access unit and
  that header the units, 107 ms at the most, are what they are without the
  option: that much early, and often not the sound of the whole stream, since a
  unit is predicted from the ones before it. The arrival times can tell of the
  loss there ([After a loss](#after-a-loss)), and a burst is muted; a check that
  fails there makes a unit silence, and not every one does. From the header on
  every sample is that of the whole stream, but for the 32 samples (at 48 kHz)
  over which a channel that was muted fades back in.
* No metadata is made up. The last position, gain and size hold through the
  silence, a ramp that has begun runs on, and the next event is on the sample
  it is on in the whole stream. The matrices of a JOC decode hold as they do
  at a concealed frame.
* The edges in a TrueHD stream are hard: filling adds no fade of its own. Units taken out of the reference
  streams at random left a median step of -35 dBFS where the sound comes back
  (116 places). In more than half of the places it is larger than any step from
  sample to sample the sound has within 50 ms, so a click can be heard. In a
  JOC stream the transform's own window fades the sound out and in, and no
  place had such a step (46 places).
* Nothing of one side is heard on the other. A block of an E-AC-3 transform
  overlaps the next by 256 samples, and those behind the place are the sum of
  both sides. The two are parted: what the group before the place still had to
  give fades out in the first 256 samples of the silence, where it belongs,
  and the group after the place fades in from nothing. For a programme of one
  substream that is, sample for sample, what the whole stream gives where the
  missing groups are there and their checksums fail. The first 256 samples
  after the silence are not the whole stream's, which has the end of a missing
  group in them; all after them are. The filter banks of the objects of a JOC
  stream span 1 217 samples more. In a group of six blocks (1 536 samples),
  which every JOC stream of the reference set has, they run empty before the
  sound comes back, and the objects are the whole stream's from one group after
  the silence on. A TrueHD unit overlaps nothing, and where nothing was muted
  every sample after the silence is the whole stream's.
* Where fewer samples than those 1 217 are missing, which takes groups of fewer
  blocks, the objects behind the silence hold the last of the sound before it,
  as they do behind a concealed group of that length. Measured with one group
  missing, full scale before it and nothing after it: with one block
  (256 samples) -37.8 dBFS over 699 samples, with two -61.3 dBFS over 443,
  with three -102.6 dBFS over 187, for a payload whose `dmx_config` is 3 or
  4; for 0 to 2, -73.1 dBFS over 240 samples with one block and nothing with
  more.
* The one thing that can reach over the silence is the correction of
  transient pre-noise, which copies from up to 1 536 samples before; none of
  134 reference streams uses it.

What can still be filled wrongly, because the stream reads the same either way:

* Two parts of one JOC programme joined, both cut in their middle, with their
  counters less than half a turn apart. Of one film the difference is what was
  cut out between them, and filling undoes the cut: a stream that was cut
  together with its picture is not to be decoded with this option.
* In a TrueHD stream whose headers are not evenly apart, a loss that took a
  header with it, where what is left and what is gone of the intervals together
  come to the interval before them: 16 units, and then two of 8. The silence is
  as long as the clock says, and that is wrong only where a branch was at the
  header that is gone. In 242 reference streams the intervals behind 12 of
  30 215 headers add up so, none of them beside a branch. To ask for two equal
  intervals before the place instead of one would leave two of the 12, and not
  fill 2.7 % of the places that are filled now: every one, in some streams.
* A loss of a whole number of turns and a little more, without a trace in the
  bytes: 1 023 groups (32.7 s) of a JOC stream, 8 192 units (6.8 s at 48 kHz)
  of a TrueHD one. The little more is filled and the turns are not seen.

`--fill-missing` is refused (exit 2) with `--on-error stop`, which ends at a
fault, with `--start`, with `--joc-tap`, and with `--metadata-only`, which writes
no samples.

## After a loss

Access units can be gone from a file with every check of the units around them
passing. The next restart header shows it in the output timing. Between the
place and that header, 107 ms at the most, the decoder predicts each unit from
units it never had, and the result is often wrong and sometimes a burst at
full scale, or over it in a render.

**Where the units are gone.** The input timing says it earlier. An encoder
that keeps its buffer as it is sends the next unit within the length of a unit,
or within the time the unit before it took to arrive at the peak rate where
that is longer. A unit without a restart header that arrives later than both
is taken to follow units that are missing. A little is allowed for: in some
streams units come late one after the other for a while, each by a little more,
because the encoder lets its buffer run empty. So a unit counts where it is
later by more than a fifth of a unit than the one before it was. This rests on
what encoders do and not on the format, which lets units lie in the decoder's
buffer for up to 75 ms and lets that run empty in one step; the paragraph on
sound that is vouched for, below, is for such a stream. The report names it: the first byte
of that unit, its sample in the output, and how many samples there are to the
next restart header. A valid seamless branch and a splice carry a restart
header and are not such places, and a unit whose bytes do not read is no
evidence for the one after it. The text calls it the place of the loss and says
nothing of its length; that is the restart header's to say, in the `missing`
part it reports where it can tell.

Over the reference set, ten whole films and excerpts of two dozen others, about
a hundred million units, no place was found that is not one, and four films
that lost units in earnest have the places their damage is at and no other. One
unit taken out at every place where the next has no restart header was found in
99.99 % of the reference set, two in 99.998 % and five in all of it; in the
film that hides the most of them, one unit in 99.7 %. A loss that is not found is one whose units arrived early
enough to hide it.

**Sound that is vouched for.** A decode holds the units back from such a place
to the restart header that ends it, 128 of them at the most and nowhere else,
and reads them with a copy of the decoder first. That header is the one after
which every substream of the presentation has had one of its own; it speaks for
the units before it and for none after it. Where its check word is the one of
the samples before it, the output timing of every substream goes on and no unit
had a fault or samples over its `max_bits`, nothing is missing: the sound is
written as it is, the exit code stays what it was, and the report says of the
place that it is `sound`. The check word is that of the presentation's own substream and is made
of every sample of every channel written. It has 8 bits, so wrong sound passes
it once in 256 times; the output timing has 16 bits in each substream, and a
loss leaves it in place only where 65 536 samples are gone, or a multiple.
Where no such header comes within 128 units, a unit does not read or the
stream ends, nothing is vouched for.

**What is muted.** `decode --on-burst mute`, the default, listens from such a
place to the restart header and nowhere else. Where the peak of an access unit
rises 6 dB over the peak of the half second before the loss (taken as -60 dBFS
where it was quieter), or reaches -1 dBFS, the output is silent from that unit
to the restart header. It fades out over 32 samples at 48 kHz, holding the
last sample before the unit, and in over 32 at the header; at other rates the
fade is as long in time. What rises less is left as it was decoded: most of
what follows a loss is close to the programme, and silence would be the larger
fault. Where less than half a second came before the loss, what there was of
it counts, and where there was none, only -1 dBFS does. Silence that stood in
for damage does not count as sound, nor does an earlier stretch of this kind.

A decode of a channel presentation mutes all its channels: they come from
common matrices, and a burst is in most of them. A decode of the object
presentation to samples, an object output and a render mute the object or bed
channel the burst is in, before the render; a
presentation of beds alone, or of beds and an intermediate spatial format, has
no objects, and is muted whole. Measured
over losses made in object streams, muting every object in place of the ones
with a burst took ten times as much sound that was not damaged and left more
of the bursts, not less, and so did muting after the render. Object Audio
Metadata is written through the stretch as it was read.

The run says the first 20 places on stderr and how many more there are, and its
report has the first 256 in `delivery.suspect`
([`exit-codes.md`](exit-codes.md#the-state-of-a-delivery)). `verify` says them
on stdout with the rest of its report, and at the top of that of `--json`, as
`suspect`; it and `--metadata-only` go by the headers, and vouch for nothing.
Muted samples are
a finding, and the run exits 7. A place where nothing was muted changes no exit
code. A stream without such a place is written as before, byte for byte.

`--on-burst keep` writes what was decoded, and says the places all the same.

## A change of configuration

A major sync may say the stream is now something else: another substream
count, another `substream_info`, another number of samples to the unit,
another sampling rate (`StreamConfig::incompatible_with`). A decoder stops
there by default (`OnConfigChange::Stop`): the unit is not decoded and the
change comes back as the error `ConfigChanged`, everything before it sound.
That is what it always did.

With `OnConfigChange::Continue` it follows the change. The unit that carries
the major sync is decoded once, with the new configuration, and is neither
left out nor read twice. Everything a substream carries starts again, as at
the first unit of a stream: the parser state, the filter histories, the
matrices, the lossless check word, the damage. The counters do not:
`DecodeStats` counts on across the change, and the timing model keeps the
units, jumps and branches it has counted while what judges continuity
starts again (`TimingModel::begin_again`): the input timing of the unit
before the change and the output timing of each substream's last restart
header say nothing of the timing after it, so the first restart header of
each substream after a change has no output delta, as at the start of a
stream, and its lossless check is not made. The change is reported beside
the samples of the unit that carries it (`Decoder::decode_following`, or
`Decoder::config_change` afterwards): the index of the unit, what changed,
and the configuration before and after.

A presentation exists under a configuration when a decoder could be set up
for it there (`StreamConfig::has_presentation`): the stream carries it, or
carries the presentation under it that it is a copy of. So a change from
eight channels to six leaves the eight-channel presentation in place as a
copy of the six, with six channels. A presentation the new configuration
cannot make at all is gone: its decoder gives the error `PresentationGone`
at every unit until a change brings it back, and decodes it from the unit
of that change on; while it is gone it gives no samples, never empty ones
and never another presentation's, and counts no unit and no sample.

A presentation the first major sync does not carry is refused before
anything is written (`presentation N is not available`, exit 2), even where
a change brings it later: `decode -p 3` of a stream that opens as 5.1 and
turns to objects writes nothing. The `dlbtruehddec` element of the Dolby
Reference Player refuses the object presentation of such a stream too
(round 10); truehdd 0.7.1 writes it from the change on.

`info` describes the stream as its first major sync configures it, and lists
no parts: of a stream whose configuration changes, its `Integrity:` line
counts the changes `verify` names, and the duration and the access units run
to the end of the file.

The channels of a presentation may change under one configuration, too: a
restart header of its top substream that declares another `max_matrix_chan`
changes how many channels it has, and a major sync that assigns them
otherwise changes which they are -- its six, its eight (with the flag that
restricts the eight), the bed and intermediate spatial format of its
sixteen, or the assignment of a DVD-Audio stream: whatever field
`ChannelLabel::presentation` reads its labels from. Neither is part of a
configuration, and a decode used to write the units after either under the
header and the channel mask of the first: twelve channels of samples under a
header of ten is a file no reader can take apart. Since round 8 each is met
as a change of configuration is (K10). A decoder reads the restart header
opening the segment of the presentation's top substream before it decodes
the unit, without touching any state (`RestartHeader::peek`), and holds its
count to the count the presentation is decoded with; stopping, it stops
there with `ConfigChanged` ("the channel count", "the channel assignment").
A change the look before cannot see -- a restart header in a later block of
the segment, or one in a segment the directory says carries none -- is met
once the unit is decoded: the count the presentation came to is held to the
count before it, and a decoder that stops returns the change and lends none
of the unit's samples. A decoder that follows decodes the unit and reports
beside it what the unit did change (`Decoder::config_change`): the count
when its channels are not as many as before, their assignment otherwise, so
a restart header whose block fails, the unit concealed with the channels it
had, is reported where a later one sets the new count up. Nothing is set up
again, since the restart header sets the substream up for the channels it
declares. `Decoder::channel_change` says what the look before the unit
sees. A change carried by a duplicate that is dropped begins the next unit
written.

A change of the channels is one presentation's. `MultiDecoder` stops the
presentation it changes and goes on with the others, each coming to what a
decoder of its own comes to: `decode -p all` writes each presentation's file
as `decode -p N` does, the one changed ending where its own decode ends
(`MultiDecoded::stopped`, and the presentation's `Strict::Fault` in a strict
pass). A change followed is named for the unit
(`MultiDecoded::config_change`), whichever presentation it changed.

`verify` names either `config.changed` at the unit: a restart header, in
any block of a segment of any substream, whose `max_matrix_chan` is not the
one before it, and a major sync whose labels for a carried presentation are
not those of the major sync before it. It files one finding a unit, and
what it names is the first it meets: what a major sync changes, then what a
restart header does. A major sync that differs from the stream's first in
what `verify` counts as a configuration is a finding at every major sync
that differs, as it always was; the count of channels a restart header of
such a unit changes is that unit's finding already. The major sync that
brings the first configuration back is a finding too, named for what it
changes of the one before it, in the order a change away is named: the
substreams (`substreams 2 -> 4, back to the first major sync's`), then the
channels of a presentation, then the format. Before round 10 such a return
was named for the channels of a presentation it brings back, and one that
changed the rate alone was not named at all. The extractor passes over a
unit whose major sync fails its CRC, and the checks hold to the same for
whatever hands them units: such a major sync is no configuration to come
back from or to, and changes no programme (below).

The object programme a payload is held to is the one the major syncs
declare (round 10, I1). A major sync whose CRC holds and that declares
another programme than the one in force, as two object encodes laid end to
end do, starts it again: the payloads from there on are judged against the
first usable one of them and against that major sync, and `evo.oamd_unusable` and
`evo.program_mismatch` say nothing of them. Before, every payload after such
a change was judged against the first payload of the stream, and a decode
that split at the change exited 7 on them. A programme the payloads change
while the major syncs declare the same one is still refused.

The written streams `change-channels`, `change-rate` and
`change-presentation` (`crates/oadec-synth/src/change.rs`) carry one change
of each kind, recipes laid end to end, and the tests hold every sample of
them to what the recipes were written from. The fixtures laid end to end
do the same for the streams of other encoders, an object stream among them
whose object presentation a change takes away and brings back.

## Several presentations in one pass

A presentation reads the substreams under its own, and the four
presentations of an object stream read substream 0 four times when each is
decoded by itself. `MultiDecoder` decodes every presentation asked for in
one pass, and each substream of a unit once.

Shared, once a unit for every substream a selected presentation reads: the
segment parse and its state (restart headers, block headers, filter and
matrix coefficients, the Huffman decoding of the samples), the prediction
(FIR and IIR) and the recorrelated channels, and the matrix and delta
coefficients with their interpolation at the end of the unit. Each
presentation's own, from there on: the rematrixing, which reads the
recorrelated channels of every substream the presentation reads through the
matrices of its top substream; the dither and the noise those matrices
draw; the remap to output channels and the output; the lossless check word,
the `max_bits` check and duplicate detection, which read the output; the
timing model, which hears the restart headers of the substreams the
presentation reads; its damage, its concealment and its counters.

So the sharing ends just before the matrices. That is where a presentation
starts to differ from another: the matrices of substream 1 make the
six-channel presentation and are no part of the eight-channel one, which
the matrices of substream 2 make out of the same coded channels. Every
presentation has a top substream of its own, so each set of matrices still
runs once a unit; only a presentation that is a copy of the one under it
runs the matrices of that one a second time, to keep everything of it its
own.

Damage is a view of each presentation over the shared decoding. A fault in
a substream's segment silences every presentation that reads it until its
next restart header, and those alone; a unit whose framing fails silences
every presentation. The substream is parsed again as soon as one
presentation reads it, so a presentation still waiting does not hold
another back. What a restart header does not set again, the check word of
the unit before (duplicate detection) among it, is kept per presentation.

Whether a unit is a duplicate, though, is decided for the access unit and
not for each presentation (round 8, K8). A unit whose restart header
restates the output time of the restart header before it and whose output
repeats the unit before is dropped; the samples that confirm it were each
presentation's own, so where the two channels of a stream repeated and its
six did not, the two-channel presentation dropped the unit and the
six-channel one kept it, and the presentations of one stream came out of
different lengths. A presentation now drops the unit only where, besides
its timing and its own samples, every substream segment of the unit repeats
the bytes of the unit before: what a presentation that does not read the
substreams above it knows of them without decoding them. A unit written
again whole is dropped by every presentation, as before; one whose upper
substreams carry other samples is kept by every one. A timing that repeats
alone drops nothing, and the one Dolby decode of a unit that repeats the
time of a unit without a major sync before it kept it (round 7, holdout-08);
so does this decoder, whose timing is that of the restart header before.

Every presentation is what a `Decoder` of it alone gives, sample for
sample, with the same faults and the same counters; the tests hold the two
to that on every fixture and recipe, damaged and changing. Four
presentations of the object fixture in one pass took 54 per cent of the
processor time of four decoders one after the other (2.39 s against 4.45 s
for a hundred passes over it, release build), with the same peak memory, and
no substream decoded twice where four decoders decode substream 0 four
times, 1 three times and 2 twice
(`crates/oadec-truehd/examples/presentations.rs`). On two object streams of
a library the share was 66 and 78 per cent: the matrices, the dither and the
checks of each presentation stay its own, and they weigh more there.

On the command line, `decode -p all` writes every presentation in one pass,
each to a file of its own ([`streaming.md`](streaming.md#every-presentation-in-one-pass)),
while `verify --decode` keeps a decoder of its own for each presentation,
each on a thread of its own. The one pass on one thread took a third less
processor time there and half as much again of wall-clock time, on the
object fixture a hundred times over, and `verify --decode` is the check a
delivery is held to, run on whole films: the clock comes first. The strict
decode of the one pass (`MultiDecoder::decode`), where each presentation
stops at its first fault as a decoder of its own does, makes the checks
`verify --decode` makes, which a test holds on every fixture and recipe,
damaged and cut.

## A decode on threads

`decode --threads N` decodes one presentation on N threads: the one that
decodes without the option, and N - 1 that read ahead of it. N is 1 to 16,
and 1 when the option is absent: no thread is begun then, and the decode is
the one it always was. The checks of `verify` have a thread of their own
beside the decode in either case, which N does not count.

A restart header sets everything its substream carries (*Restart header*,
above), so a run of access units that opens with a major sync and a restart of
every substream the presentation reads can be decoded from nothing. The units
are gathered into such runs, of 5 120 samples or more (128 units at 48 kHz, 32
at 192 kHz) up to the next major sync. A thread reads a run whole, its
segments, its filters and its matrices, into a `Section`; then the decode takes
the units of the stream in order, as it always does, and where a unit is the
next one of a section it takes the samples and the state from there and does
not read its segments. What reads across the first unit of a run is therefore
the decode's alone and is never put together from parts: the lossless check
word of the section before, the timing and the branches, the duplicates, the
damage, the changes of configuration, the counters, the messages and their
order.

A section holds sound units only. A run in which a segment fails a check, the
configuration or the channels change, a restart is not where streams have it,
or the first major sync leaves the top substream of the presentation out of
it has no section, and the decode reads it itself. So what is written, what
is said and the exit code are the same for every N, on a sound stream and on
a damaged one; the tests and two fuzz targets (`truehd_threads` and
`truehd_threads_repaired`) hold the decodes to each other.

* **What N does.** The decode itself is one of the N threads. Where it comes
  to a run no thread has begun it reads that run and does not wait, so
  threads that get no processor cost next to nothing. Past N = 3 the decode
  gains little or nothing: the checks of the stream beside it are then the
  longest part.
* **Memory** grows with N, by the runs that are on their way: one more than
  there are threads, and 32 MiB and one run at most, units and samples
  together, whatever N and the sampling frequency are. Past either the decode
  takes the next run whether a thread has read it or not. Where no run
  follows the ones on their way, after the last major sync of a stream or
  where the decode has stopped, 256 units wait behind them at most.
* **Presentation 0** is decoded on one thread whatever N is. Its two
  channels decode faster than the stream is checked, and there is nothing to
  gain.
* **Major syncs far apart.** A run has 256 units at most, which a stream with
  the major syncs the format asks for never comes to. Where the next one is
  further than that, or does not come, the units gathered are decoded as they
  are without the option, and so are those after them up to a major sync: a
  stream that has one major sync alone is decoded on one thread.
* **Which decodes.** To samples, to a DAMF set or an ADM file, and with
  `--render`, from a file and from standard input. `-p all`, which decodes
  each substream once for every presentation, and `--metadata-only` refuse the
  option. An AC-3 or E-AC-3 stream takes it, and the run says that it changes
  nothing.
* **A panic** of the decoder, which is a fault in it, ends the decode as it
  does without the option. A thread that read ahead has met it before, and
  would tell it a second time through the panic hook of the process. `oadec`
  asks for it to be told once (`oadec_engine::threads::quiet_threads`); the
  library sets no hook by itself, and a program that uses it may ask too.

## FBB (DVD-Audio)

DVD-Audio carries MLP in the FBB syntax, the one TrueHD's FBA grew out of.
Dolby's description leaves it out (section 1), so what oadec reads of it rests
on these, and on measurement:

* **The major sync** is 28 bytes, the CRC-16 of the FBA one over the first 26
  (measured, `01-fbb-major-sync-crc.json`). After the sync word come the word
  length codes of channel groups 1 and 2 (0, 1, 2 = 16, 20, 24 bits), their
  sampling-frequency codes (the FBA codes; 0xF: no group 2), 11 bits, and a
  5-bit channel assignment; then the signature, `flags`, 16 reserved bits,
  the variable-rate bit and the peak data rate, the substream count, four bits,
  and `substream_info`, where FBA has them. The layout is the one FFmpeg's MLP
  parser reads (`ff_mlp_read_major_sync`). The eight bytes before the CRC are
  a channel meaning laid out otherwise than FBA's; they are kept and not read.
  A Meridian-encoded stream sets `flags` bit 14, as Dolby's encoder demands of
  an FBB stream for DVD-Audio.
* **Substreams.** At most two, both restarting on 0x31EA (FFmpeg's MLP
  decoder). With two, substream 0 carries a two-channel downmix and both
  together the whole programme, presentations 0 and 1; with one, substream 0
  carries all of it. `substream_info` says which, as in FBA. The access unit,
  the block and the decoding are those of a TrueHD 0x31EA substream.
* **Channel assignments** 0 to 20 name the channels in two groups, in this
  order in the stream (the surrounds are labelled back channels, a single one
  `Cb`, as FFmpeg's layouts have them):

  | Assignment | Group 1 | Group 2 |
  |---|---|---|
  | 0 | C (mono) | |
  | 1 | L R | |
  | 2 to 6 | L R | Cb; Lb Rb; LFE; LFE Cb; LFE Lb Rb |
  | 7 to 12 | L R | C; C Cb; C Lb Rb; C LFE; C LFE Cb; C LFE Lb Rb |
  | 13 to 17 | L R C | Cb; Lb Rb; LFE; LFE Cb; LFE Lb Rb |
  | 18 to 20 | L R Lb Rb | LFE; C; C LFE |

  The sets and their sizes are FFmpeg's (`mlp_channels`, `mlp_layout`); the
  order is the group order, which FFmpeg's decoder confirms by moving the
  surround pair of 18 to 20 behind the centre and the LFE, and which
  Meridian's encoder prints for assignment 20.

`decode` takes the widest presentation an FBB stream carries when none is
named; the object outputs refuse one, which has no object presentation. A
stream whose second channel group runs at another rate than the first is
refused by name (exit 2): the decoder has one output rate.

Measured (`docs/audit/evidence/verification-upgrade-2026-11/09-fbb.json`): the
96 kHz, 24-bit, six-channel stream Meridian's encoder wrote (assignment 20, two
substreams) decodes identical to FFmpeg on every channel and every sample, and
every one of its 4 499 lossless check words holds in both presentations. Five
channels are identical to their source files over all 30 seconds; the sixth
is one sample apart from its file, which FFmpeg's decode and the check words
place in the file, not the decode. The downmix matches the coefficients the
encoder printed to within -82 dB. FFmpeg's FATE sample, a 16-bit stereo
sample (identical to its source but for the very last sample, where FFmpeg
agrees with oadec), and the four fixtures FFmpeg's encoder wrote for the tests
decode identical to FFmpeg.

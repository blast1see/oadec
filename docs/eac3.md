# E-AC-3 format notes

Facts about AC-3 / Enhanced AC-3 (ETSI TS 102 366 V1.4.1) that the decoder
relies on and that took a measurement or a second reading to pin down.
Clause numbers refer to that document unless another is named; "measured"
means checked on the streams recorded under `docs/audit/evidence/` and, for
September 2026, `docs/evidence/`.

Two coding tools are not described the same way in every edition of the
standard, so this file names the document each time: **ETSI TS 102 366**
V1.2.1 (2008) and V1.4.1 (2017), and **ATSC A/52** :2012 and :2018. The
four are the same specification, and for enhanced coupling they disagree.

- **Syntax detection.** `bsid` sits at bit 40 of every syncframe for both
  syntaxes (AC-3 after `syncword crc1 fscod frmsizecod`, E-AC-3 after
  `syncword strmtyp substreamid frmsiz fscod numblkscod acmod lfeon`).
  `bsid <= 8` is AC-3, `11..=16` is E-AC-3, 9 and 10 must not be decoded
  (clause E.1.3.1.6).
- **Reduced sample rates.** V1.4.1 reserves `fscod == 3`; earlier revisions
  put `fscod2` in the two bits that otherwise carry `numblkscod`, with six
  blocks per frame. The header parser keeps that reading.
- **Frame CRC.** `crc2` checks when the CRC-16 (`x^16 + x^15 + x^2 + 1`,
  register 0) over the frame without its sync word ends at zero; for AC-3
  the first 5/8 of the frame (`(words >> 1) + (words >> 3)` words) checks
  the same way for `crc1` (clause 6.10.1). Measured: 0 failures on 3.3
  million frames.
- **SNR offset.** `snroffset = (((csnroffst - 15) << 4) + fsnroffst) << 2`;
  the text of clause 6.2.2.1 leaves the precedence to the reader.
- **Default coupling band structure (E-AC-3).** Table E.1.12 is indexed by
  the absolute coupling sub-band number; the transmitted `cplbndstrc[bnd]`
  is relative to `cplbegf`. With `cplbegf = 11` the default gives 2 coupling
  bands out of 4 sub-bands. Copying the table by relative index desynchronised
  every frame of the stereo stream (measured, then fixed).
- **Dither.** Zero-bit mantissas take random values when `dithflag` is set,
  and the standard leaves the sequence to the decoder (clause 6.3.4). Two
  decoders with sequences of their own never write the same samples: they
  agree as far down as the dither of either, 35 to 55 dB below the signal.
  Dolby's decoder draws the same values every time it decodes a stream, so
  its sequence can be read off what it writes, and oadec draws it
  (`crates/oadec-eac3/src/dither.rs`). With the dither on, a decode here is
  then the decode of Dolby's decoder wherever the two read the coded
  coefficients alike. Nothing of that decoder was opened: it was run, on
  streams written for the purpose and on streams of a library, and what it
  wrote was read.

  What it draws:

  - **The generator.** A state of 16 bits, `x -> x * 47989 + 3`. A value
    takes two draws `a` and `b`, read as signed numbers, and is
    `(((a >> 1) + (b >> 1)) * 23170) >> 15` in units of `2^-15`, times
    `2^-exponent`. That is the mean of two draws times `1/sqrt(2)`: within
    0,7071, spread as a triangle, with the power of an even spread within
    0,5.
  - **Sixty states.** For each of the six blocks of a frame and each of the
    five full-bandwidth channels, one for the channel's own coefficients and
    one for those it takes from the coupling channel. A state moves by what
    is drawn from it and by nothing else. A channel whose `dithflag` is clear
    draws nothing, and the LFE is not dithered.
  - **AC-3, and a dependent substream.** The states go on from frame to
    frame: block 0 of a channel takes up where block 0 of the frame before
    stopped. They start as the run of a second generator, `g -> g * 47989 +
    1` from 1: block by block and channel by channel, a step for the own
    state and a step for the coupled one.
  - **An independent E-AC-3 substream.** Every frame seeds all sixty anew,
    from the 16 bits that end 18 bits before its end: what stands before
    `auxdatae`, the bit after it and `crc2`. The second generator runs from
    that word, through the thirty own states and then the thirty coupled
    ones. The encoders behind a library write a different word there in
    every frame and the same run of words in every stream (`17f4 150a b7ab
    e15e` ...); FFmpeg's encoder leaves nought there, and Dolby's decoder
    seeds from the nought. A dependent substream is not seeded from its
    frames, whatever stands there: 226 of its frames in two streams have
    something, and it goes on through them.
  - **The adaptive hybrid transform.** A coefficient without bits takes no
    dither before the transform across the blocks. In each block it takes
    the next draw of that block's own state, `2 * ((s * 28378) >> 15)` with
    `s = (a >> 1) + (b >> 1)`: the ordinary value times `sqrt(6)`, the size
    the transform would have given six of them. Before, this decoder put six
    values through the transform, as FFmpeg's does.

  How it was read. `oadec-synth` writes an AC-3 stream in which no mantissa
  has a bit, every exponent is 8 and every block asks for dither (`cargo run
  -p oadec-synth --example dither_probe`), so that what a decoder writes for
  it is its dither and nothing else. Taken back through the transform, which
  windowed overlap-add makes exact, Dolby's decode of it is whole numbers of
  `2^-15`. The run of them closes after 16 384 values. Two readings of one
  place differ by 23 170 or not at all, and the values modulo that are one
  for every place: the states of a generator that visits each state once.
  Their ranks go `q -> 9081 q + 8719` modulo 16 384, which is two steps of a
  generator whose multiplier squares to 9081, and of the 64 generators of 16
  bits that the rule allows one gives every block of every channel of the
  decode as a run of its own, 474 of 474 (`tools/dither_probe.py read`). The
  states the blocks of the first frame start from are then 12, 14, 22, 24 ...
  steps of the second generator from 0, and a block is 253 values on one
  frame later, or 133, or 73: as many as its channel has coefficients. On a
  real stream, Dolby's decode less this decoder's decode without dither is
  Dolby's dither alone. The coupled states were read that way on an AC-3
  stream, the tail word by trying every bit offset of the frame against the
  states of eight frames (one offset fits all eight), and the hybrid rule on
  952 values, all of which it gives.

  What it gives, against Dolby's decode. On the stream without a bit, every
  sample to the rounding of a 32-bit float: 138 dB. On a minute of each of
  45 streams of the corpus (11 AC-3 and the 34 E-AC-3 that use neither
  coupling nor spectral extension nor the hybrid transform; two, six and
  eight channels), the band from 12 to 18 kHz stood at -3,0 to 31,4 dB at
  the median of a stream's channels and stands at 77,2 to 107,8, and the
  band from 6 to 12 kHz at 86,9 to 119,0 where it stood at 2,1 to 115,2.
  Over the whole band a channel of the four clips of the media test, the
  LFE aside, stood at 31 to 64 dB and stands at 95 to 139. What this decoder
  adds where a stream has no bits is at the level of what Dolby's adds to a
  hundredth of a dB in every channel, and of Dolby's the part that is not
  this decoder's is 68 to 90 dB under it, which is the rounding of Dolby's
  floats (`tools/dither_probe.py against`). One sample of one clip is apart
  for another reason: Dolby's decoder holds a sample at full scale where
  this one writes 1,0054. The objects of a JOC stream are made of these
  channels, and stand with them (`docs/joc.md`).
  `docs/audit/evidence/engine-round-2026-11/51-the-dither-dolbys-decoder-draws.json` is the record.

  What it does not reach:

  - **The coupled region of an E-AC-3 stream.** The dither is right there
    too: what a channel gets in a sub-band is its own run times its coupling
    coordinate. What Dolby's decode has more there is not dither. Its
    decoders decorrelate the coupled channels of an E-AC-3 stream, and this
    one does not: the next point. The 10 streams of the corpus that use
    coupling in E-AC-3, most of them with spectral extension or the hybrid
    transform as well, gain in the channels' own region and stand where
    they stood above it.
  - **A coupling channel coded with the hybrid transform** is given no value
    by annex E for its coefficients without bits (`hebap` 0), and the
    transform across the blocks has nothing to give them. What Dolby's
    decoder gives them has since been read, and a decode draws it unless it
    is told not to (below).
  - **Frames of fewer than six blocks** and **a substream converted from AC-3**
    were in no stream of this measurement. The first take the states of the
    blocks they have; the second is taken as the independent substream it is.

  **The fill of a hybrid-transform coupling channel.** Dolby's Reference
  Player 4.3 gives a coefficient without bits of a coupling channel coded
  with the hybrid transform a value in every channel coupled to it that
  asks for dither. Read off its decodes of five streams of round 8 (three
  encodes of test signals and two streams of a library; 316 548 such
  coefficients of the centre), the value is the coupled dither of
  ordinary coupling at the size of the hybrid transform's own:

  - drawn where the coupled dither of ordinary coupling is drawn, after the
    coupling channel is taken to each coupled channel and before spectral
    extension, whose notch at the border of its region then takes it too;
  - in block `blk`, for channel `ch`, the next draw of the channel's
    coupled state of that block, one draw for each coefficient without bits
    in rising order and none for the others;
  - `2 * ((s * 28378) >> 15)` in units of `2^-15`, the ordinary value times
    `sqrt(6)`, times the coupling channel's exponent and the channel's
    coordinate.

  What is left of Dolby's decode in those coefficients of the centre once
  that is taken out stands at -93,9 to -78,6 dB of what is there, -89,8 dB
  over the five streams; every other candidate (another state, the ordinary
  size, a draw before the transform across the blocks, one sequence shared
  by the channels) leaves as much as there is or more. The centre is the
  channel this could be read on: Dolby's decoders decorrelate the other
  coupled channels (the next point), so of those only a correlation with the
  same draws was seen, not the values. Enhanced coupling with a coupling
  channel coded with the hybrid transform was not measured.

  What was measured is the independent substream of a 5.1 programme, and
  the fill goes further than that unmeasured. In a dependent substream the
  dither states are not seeded from the frame but run on from frame to
  frame, as in AC-3 (above); where such a substream has a coupling channel
  coded with the hybrid transform, the fill takes the next draws of those
  states as it takes them in an independent one. In 2/0 the right channel
  takes the sign of the phase flags (A/52 clause 7.4.1) on the fill as on
  every coupled coefficient. Neither was read off Dolby's decoder; the 2.0
  streams of the exam below saw no harm from the fill, which does not show
  the sign.

  The fill is the default, in standard coupling only, of the library
  (`AhtCouplingFill`, `Decoder`, `ProgramConfig`, `PcmOptions` and the
  options of an object decode alike) and of the command line: an object
  decode, a render and `compare` take it as a decode to samples does.
  `Decoder::set_aht_coupling_fill(AhtCouplingFill::None)` (and
  `ProgramConfig::aht_coupling_fill`), or `decode --aht-coupling-fill none`,
  leaves the coefficients at zero, as the standard has them and as the
  default did up to 0.14.0; `compare` has no such option. With the dither off
  (`--no-dither`) nothing is drawn and a decode is the same to the bit
  whatever is chosen. A decode does not say the default; with
  `--aht-coupling-fill dolby` given it decodes the same and says so on
  stderr once the command line is accepted and the stream has opened. For
  an E-AC-3 object output or render, the line appears when the object
  programme has opened. A refused object request prints no fill line.
  An accepted TrueHD decode or a decode without dither reports that the
  option changes nothing.
  `tools/aht_cpl_fill.py` states the rule again in Python, checks it against
  values read off Dolby's decodes, and sets a decode with the fill and one
  without against a reference decode.

  What the fill gains was first measured in round 8 (rows M9.8 and M9.8b,
  whose thresholds were written down before they were run). On
  the five primary streams of the first row, each with a coupling channel
  coded with the hybrid transform, the fill brought the centre's coupled band
  28,72 to 58,94 dB closer to Dolby's decode; with the dither off, and on
  the 149 streams without such a channel, the decode stayed the same to the
  byte, and in the two streams checked for it the coupled band of the other
  four channels lost nothing. The row still fell, as written: on a stream
  of noise at 384 kbit/s the whole band came 3,99 dB short of the bound,
  where 3,0 dB were allowed, what is left there being the floor of the
  hybrid transform in the coefficients that do have bits; on a sixth,
  supplementary stream, a tone with dither at 384 kbit/s, the gain was
  18,72 dB, short of the 20,0 dB asked, at the floor of a 32-bit float. Of the two streams of the second row one met every condition
  (42,82 dB); the other has the hybrid transform in 741 of its 750 frames
  and no coefficient without bits in a coupled band, so the fill never drew
  there and the row could not be measured, which is not a pass. The
  thresholds were not loosened, and the fill stayed an option
  (`docs/audit/evidence/round-8-2026-12/m9-coupling.json`).

  Why it is the default since then (round 12): an exam of other streams,
  300 seconds of each of 13, whose streams, places, measures and thresholds
  were fixed and sealed before any of them was decoded by Reference Player
  4.3.

  | measured | 5.1 at 256 kbit/s, 7 streams | 2.0 at 128 kbit/s, 6 streams |
  |---|---|---|
  | coupled band of the centre against Dolby's decode | 38,62 to 55,15 dB without the fill, 96,18 to 111,09 with it; gain 46,97 to 70,60 (20 asked) | no centre |
  | whole band of the centre | +0,03 to +21,78 dB (no loss allowed) | no centre |
  | whole band of the other channels, the worst | -0,00009 dB (-0,5 allowed) | +0,00018 dB |
  | LFE | the same bytes | none |
  | with `--no-dither` | the same bytes | the same bytes |

  In 5.1 that is a gain in the centre. In 2.0 it says only that no harm was
  seen. In neither does the fill alone bring the channels Dolby's decoders
  decorrelate closer to Dolby's decode (L, R, Ls and Rs; the next point).
  Not measured in the exam: 7.1 with dependent substreams, enhanced
  coupling, and other rates than these two.

  One channel-based 7.1 stream was measured outside the exam, in round 16
  (archive id `8b86743f`, 60 s at 640 kbit/s: a core of 384 and a dependent
  substream of 256, the latter coupled in 9720 of its 11 250 blocks, with the
  hybrid transform in both; no JOC). With the fill the coupled band of the centre
  went from 43,08 to 121,04 dB against Dolby's decode. The side and rear
  pairs gained less than 0,003 dB, as their channels are decorrelated in
  Dolby's decode and not in this one by default. With the experimental
  `--decorrelate` the fill adds 13,36 to 18,91 dB there, which gives 47,32
  to 50,27 dB. It is the second 7.1 library stream of the table under the
  next point, measured here over all its coupled blocks and there from block
  300 on. This is one stream that was known before, a measurement and not an
  exam (`docs/audit/evidence/round-16-2026-12/documentation-measurements.json`). In the coupled 7.1 fixture of the tests
  (`eac3-71-coupled.ec3`) the fill changes none of the 40 frames, so that
  file does not test it. No JOC stream with a coupled 7.1 dependent
  substream has been found. The thirteen streams are not thirteen
  encoders: five of the 5.1 ones look to come from one encoding chain
  (`docs/audit/evidence/round-12-2026-12/p7-aht-coupling-fill-default.json`).

  Before this the decoder drew an even spread within 0,5 from a generator of
  its own. The scale had been measured, as a power ratio of 2,00 to a spread
  within 0,707, and read as "Dolby scales by 0,5". The power was right and
  the reading was not: a triangle within 0,707 has the power of an even
  spread within 0,5.
- **Decorrelation of the coupled channels, which Dolby's decoders do to an
  E-AC-3 stream; an experimental mode here, off by default.** Above the
  coupling begin frequency the channels of a stream are the coupling
  channel times a coordinate for each (clause 7.4), and the default decode
  makes nothing more of them, as FFmpeg's does. Dolby's decoders make more
  of them when the stream is E-AC-3, and nothing more when it is AC-3: for a
  coupled coefficient `X` they write

      a' X + sign b' D(X)

  where `D` is an all-pass of three poles along the blocks, on the same
  coefficient, fed with the coefficient of the block before:
  `(c3 + c2 z^-1 + c1 z^-2 + z^-3) / (1 + c1 z^-1 + c2 z^-2 + c3 z^-3)`.
  Both decoders of Dolby's at hand do it, and do the same.

  The mode (`oadec_eac3::decorr`, `Decoder::set_decorrelation`,
  `decode --decorrelate`) writes that form by the rule below. Its source:
  Dolby's published patents (US 9,489,956, US 9,830,916, US 9,830,917 and
  US 9,754,596) describe a decorrelator of this shape (an
  all-pass along the blocks, a weight from how alike a channel is to the
  sum of the channels under the coupling, a drawn term, a transient
  control, a ducker of the filter's tail) and give the signs of 5.1; the
  limiter's structure, a peak, a tail and a level and the factor 1,5, is
  that of the ducker of ETSI TS 103 190-1; every
  figure of the rule, the gate, the curve of its pay, the generator of the
  drawn term and what holds across blocks and frames was measured on the
  input and output of Dolby's Reference Player 4.3, and nothing of Dolby's
  code was taken. A decode with it is not claimed to equal Dolby's.

  The rule, for one channel in one frame, the centre and the LFE left out.
  Every value read is a coefficient as the plain decode has it, after
  spectral extension and the synthesis of enhanced coupling; what the
  decorrelation writes is never read back. Channel after channel in coded
  order, and in each block after block:

  1. Correlation, in each block in which the channel is in standard
     coupling: `r = <X,S>/sqrt(<X,X><S,S>)` in up to three bands of twelve
     bins under the first coupled bin, not under bin 13, `S` the sum of the
     channels in coupling in the block (the centre too, the LFE not);
     `r = 1` where either power is at most 1e-20. Each band keeps
     `c += 0,2 (r - c)`, and `c = r` in the first block after the channel
     was out of coupling.
  2. Gate: the mean power per bin of the coupled range over that of the 36
     bins under it, both smoothed by 0,2; open while the ratio is above 21.
  3. Spread: the mean `m` and the deviation `s` of `c` over every band of
     the unbroken run of coupled blocks the block lies in, and
     `h = (h + 1)/2` once in a frame in which the channel is coupled.
  4. In a coupled block the weight of coupling band `j` is
     `m 0,98^(j+1)`, plus, while the gate is shut, a draw
     `0,5 s h g V_B V_M`: a sum of twelve values of the generator
     `x = 2447824549 x + 1` (seed 1, read as signed 32-bit numbers, over
     2^32), times a gain by band and a gain by level; the weight is pulled
     towards 1 by the pay of the gate ratio. `a` follows the weight by half
     (an open gate sets it to 1; a return to coupling inside a frame
     clears it); `a'` is `a` taken towards its sign by `min(1 - T, G)` and
     `b' = sqrt((1 - a'^2) G)`. `T` is a transient control on the log
     power of the coupled range, split at bin 73 (1 in a block without
     coupling); `G = (E / 1,5 K)^2` comes from a limiter that keeps a peak,
     a tail and a level in 18 bands of twelve bins from bin 37.

  Where the measured behaviour parts from the text of the patents and of
  the standard, the code follows the measurement, in four places: the
  patents start the weight `a` afresh after a block without coupling,
  where Dolby's decoder does so only on a return to coupling inside a
  frame and keeps `a` at the start of a frame; the patents take a short
  block for an attack, where a block switch is no trigger here; the
  patents take `a` towards its sign by the limiter's gain `g`, where the
  measurement has `G = g^2`; and ETSI TS 103 190-1 moves the limiter's
  peak before its tail, where the tail here follows the peak of the block
  before.

  The all-passes and the signs, as measured: an E-AC-3 independent
  substream that is the whole programme in 2/0 without the LFE or in 3/2
  takes `c = (-0,0943624, 0,024164, -0,3956807)`, the left `+`, the right
  `-`, the left surround `-`, the right surround `+`. A 7.1 programme, a 3/2
  core and one dependent substream whose channel map is the side and the
  rear pairs (`0x1a00`), takes the same in its core, and in the dependent
  substream `c = (0,3628, 0,2546737, 0,4212551)`, the side pair `+ -` and
  the rear pair `- +`. The coupling channel coded with the hybrid
  transform is decorrelated as any other; the mode does not set
  `--aht-coupling-fill`, and is best with its default, `dolby`, without
  which those coefficients are not the ones Dolby's decoder
  decorrelates.

  How it stands against Dolby's decode, the SNR in dB of the coupled range
  of every coupled block from block 300 on, with `--aht-coupling-fill
  dolby`, by channel (L R, or L R Ls Rs; for 7.1 the two substreams apart):

  | stream (encoder, layout, kbit/s, material) | without the mode | with the mode |
  |---|---|---|
  | DEE 2/0 192 bursts | 6,0 6,1 | 44,8 53,9 |
  | DEE 2/0 192 music | 3,5 3,6 | 62,8 61,7 |
  | DEE 2/0 96 speech | 5,0 5,1 | 88,6 88,5 |
  | DEE 3/2 256 speech | 1,2 1,2 -0,1 -0,2 | 88,8 90,3 86,0 84,8 |
  | DEE 3/2 448 music | 2,6 2,7 1,6 1,6 | 61,3 55,7 52,5 75,7 |
  | enhanced coupling twin 2/0 | 3,0 3,3 | 77,9 84,4 |
  | enhanced coupling twin 3/2 | 2,9 2,8 3,9 4,9 | 75,1 77,3 76,6 79,4 |
  | FFmpeg 2/0 128 wide | 7,0 6,1 | 101,9 98,5 |
  | FFmpeg 2/0 224 ambience | 4,9 5,1 | 73,7 63,8 |
  | FFmpeg 3/2 320 ambience | 1,1 0,8 2,3 2,4 | 54,6 76,3 74,6 78,2 |
  | FFmpeg 3/2 384 bursts | 3,8 3,7 2,9 2,7 | 33,6 32,7 35,0 34,3 |
  | 7.1 library stream 384, core | -1,0 -1,0 | 81,5 81,4 |
  | the same, side and rear | -0,4 -0,4 -0,3 -0,3 | 72,3 71,6 87,8 89,4 |
  | 7.1 library stream, core | -1,0 -0,3 | 40,2 42,4 |
  | the same, side and rear | 1,8 2,1 2,0 2,2 | 50,2 49,4 47,3 49,3 |
  | DEE 7.1 384 noise, core | -1,2 -0,5 | 89,4 83,2 |
  | the same, side and rear | 1,7 1,6 1,2 1,5 | 52,3 51,8 50,8 49,5 |
  | DEE 7.1 448 noise, core | -0,1 0,6 | 91,6 90,8 |
  | the same, side and rear | 1,8 1,7 1,4 1,7 | 50,6 50,2 50,2 49,9 |

  The eleven streams of the first rows were held out of every measurement
  the rule was read from, and the rule was frozen before its one look at
  them; three more of that set have no block in standard coupling in the
  range measured. A reference model of the rule, run on the coefficients of
  this decoder, and the mode agree to 137 to 152 dB on the eleven, to 134
  to 153 dB on seven of nine streams the rule was read from (95 to 101 dB
  on one, 41 to 47 dB on the one with transient pre-noise processing
  below), and to 129 to 154 dB on both 7.1 streams of libraries. The last
  two 7.1 streams were made for the check: eight channels of noise that
  share part of their signal, encoded by the Dolby Encoding Engine 5.2.1
  (`pcm_to_ddp`, `encoder_mode` `ddp71`), the core coupled from bin 61 and the dependent
  substream from bin 37 in every block, 75 frame groups measured. With
  `--aht-coupling-fill none` the side and rear pairs of the 384 kbit/s
  stream stand at 50,2 48,8 46,0 44,8; the rest is unchanged. Forty groups
  of that stream are the coupled 7.1 fixture of the tests; the fill changes
  nothing in those forty. The command-line encoder of Dolby Media Encoder
  4.0.1 writes no 7.1 with an E-AC-3 core. In its Blu-ray mode it writes one
  with an AC-3 core; on the two such streams tried `--decorrelate` changed no
  sample.

  What the mode does not claim, and where it was not measured:

  - That it equals Dolby's decode. Some channels stand at 33 dB. On the
    3/2 stream with bursts, Dolby's coupled coefficients are the plain ones
    and the filtered ones mixed band by band to 140 dB, as the rule mixes
    them; the error lies in the first four blocks after a burst, where
    Dolby's decode lets more of the filtered part through than the
    transient control of the rule does, and from the fifth block on the two
    decay alike. How Dolby's control reads a burst there is not known.
  - A frame of fewer than six blocks runs with its own blocks; a concealed
    frame, a reset, a change of layout, mode or scope bring every state
    back to its start, the generator included. Under the full reading of
    enhanced coupling (`--ecpl-spec`), where a frame is held back one call,
    a change of mode or scope holds from the frames given after it: the
    held frame keeps what it was given under. No encoder at hand writes a
    frame of fewer than six blocks. A frame whose checksum fails is
    concealed by default, which brings the states back to their start; with
    `--on-crc-error decode` it is decoded. On a 2/0 stream with three frames that do not parse,
    Dolby's decoder leaves out about three frames of output at each; in the
    seconds after them the coupled band agrees with Dolby's to 25 to 31 dB
    whether the states start again, are kept or are set to zero (the three
    within 0.5 dB), so the choice could not be read.
  - Transient pre-noise processing runs on the decorrelated samples. On one
    quiet 3/2 stream with it (a stream the rule was read from), decoded with
    `--no-tpnp`, the decode and the reference model agree to 148 dB; with
    it, to 41 to 47 dB. Against Dolby's decoder this order stands nearer
    than the decorrelation added after the processing: on that stream by
    0.1 to 0.4 dB on three channels and 2.9 dB on the fourth, and by 9 to
    14 dB on a 3/2 stream made for the check whose bursts take the
    processing in 84 of 250 frames.
  - 2/0 with the LFE, a substream converted from AC-3, a dependent
    substream of any other programme and the core of a programme with other
    dependents are left as the standard has them. Whether a dependent
    substream follows the core is known one frame later, so with the mode
    on each independent frame waits for the frame after it, and only that
    frame is looked at: where a further dependent substream follows the one
    of 7.1, the core and the 7.1 substream are decorrelated and the further
    one is left as it is. No such programme was measured.
  - `--core-only` takes its scope from the programme, not from what it
    writes: the core of a 7.1 programme is decorrelated as in the whole
    programme.
  - The objects of a JOC stream are made of the plain core, with the option
    or without, as Dolby's decoder makes them; an object output and a
    TrueHD stream refuse it.

  On the command line `decode --decorrelate` turns it on for a decode to
  samples (`--format pcm`, `wav`, `caf` or `w64` to a file, and `pcm` or
  `wav` to standard output). The summary (`Decorrelation:`) and the JSON
  report (`decorrelation`) say, for the programme, the outcome of every
  frame of its substreams: applied, or not and why
  (`decorrelation not applied: AC-3 stream`, `... no coupling`,
  `... unproven mapping (programme has dependent substreams)`, `... concealed
  frame` and the others of `NotApplied`), and how many frames each. With
  the mode off nothing waits and the decode is the same to the byte. The
  example
  `cargo run --release -p oadec-eac3 --example decorrelate -- in.ec3 out.wav experimental core-only`
  decodes the independent substream with the scope given by hand.

  Before round 9 the mode used a weight of this decoder's own, fitted on
  FFmpeg's stereo test signals coupled from bin 49
  (`docs/audit/evidence/engine-round-2026-11/52-what-dolbys-decoders-do-to-coupled-channels.json`,
  `tools/coupling_mix.py`): it held the coherence of a pair within 0,10 of
  Dolby's on most of the signals it was fitted near, left a coupling channel
  coded with the hybrid transform and every programme with dependents
  alone, and on a stereo stream of a release was further from Dolby's
  decode than a decode without it. Round 8 corrected the signs of the 5.1
  surround pair and rejected a second fit on its holdout
  (`docs/audit/evidence/round-8-2026-12/m9-coupling.json`). The filter of
  the first family and both signs of the front pair were read in that
  record; the rule above replaces the fitted weight.
- **Decoder delay.** The first 256 output samples are the first block's
  half window over silence. The Dolby decoder drops them; FFmpeg and oadec
  keep them, and `decode --drop-decoder-delay` leaves them out
  ([`output.md`](output.md#--drop-decoder-delay)). Object metadata counts time from the first frame's first
  sample, so the object output drops them too; with them dropped, output
  sample `n·1536` is the first sample of frame `n` on the encoder's
  timeline, and an event is placed there plus its `smploffst` with nothing
  taken off (round 10: before, the delay came off the events too and they
  were 256 samples early against the same encoder's TrueHD).
- **Block switching.** The pair of 256-sample transforms takes the even
  coefficients for the first half and the odd ones for the second, as
  clause 6.9.4.2 says; swapping them ruins every switched block (tried).
  Clause 6.9 is self-consistent: the forward transform of clause 7.2.3.2
  followed by the inverse reconstructs to 1e-9 in the unit tests.
- **Window.** The Kaiser-Bessel-derived window with alpha 5 computed in
  double precision matches the five-decimal table 6.33 within 6e-6.
- **AHT.** The inverse DCT of clause E.2.4.5 is `C(k,m) = sqrt(2) sum_j
  R_j X(k,j) cos(j(2m+1)pi/12)` with `R_0 = 1/sqrt(2)`; the text extraction
  of the PDF garbles it.
- **Gain-adaptive quantization.** The helper array of clause E.2.4.2 marks
  a bin as gain-coded from its `hebap` alone, but clause E.2.4.4.2 says
  `gaqmod == 0` transmits no gain words and uses the plain quantizer
  throughout. Reading a gain word for those bins reads the wrong bits (and
  crashed the decoder before the low-rate material was made).
- **The precision of a coefficient.** The standard gives values and leaves open
  how exactly they are worked out. Dolby's Reference Player 4.3 was measured,
  from its output alone, to work in whole numbers, and oadec takes the same
  steps (`crates/oadec-eac3/src/fixed.rs`). A coefficient is a mantissa of 15
  bits and a sign, and an exponent of its own:
  - the levels of the symmetric quantizers (clause 6.3) are taken to the
    nearest `2^-15`;
  - a gain-adaptive mantissa is cut to `2^-15` towards nought, and a large
    negative one mirrors the positive one, without the constant the table has
    for it;
  - the transform across the six blocks has its cosines to the nearest `2^-13`,
    adds up exactly, and its result is rounded down to 15 bits;
  - so is the product of a coupled coefficient and its coordinate, or its
    amplitude in enhanced coupling;
  - rematrixing takes the two channels to the smaller of their exponents,
    rounding down, and adds and subtracts there. A hybrid-transform coefficient
    of nought leaves the other channel as it is.

  A channel that nothing else sets apart from Dolby's decode stood 85 to 106 dB
  above the difference and stands 139 dB above it, the floor of a 32-bit float
  output. Not measured: `hebap` 18 and 19, the large codes of gain 2 at `hebap`
  13 to 16, the phase flags of a coupled 2/0 stream, a coefficient at or above
  full scale, and rematrixing of a hybrid-transform coefficient that has no
  bits and draws no dither, which is taken to leave the other channel as it is.
  The full enhanced coupling process (`Options::ecpl_full`) rounds no products.
- **Getting AHT and spectral extension to appear.** No film in the corpus
  used either. Encoding 5.1 material with DEE `pcm_to_ddp` at 384 kbit/s
  gives AHT in almost every frame, and at 192 kbit/s spectral extension in
  every frame as well; below 192 the encoder refuses 5.1. Measured in
  `docs/evidence/2026-09-09.md`.
- **Rematrixing comes before spectral extension, and ends with the narrower
  channel.** Clause E.2.6 extends a left and a right channel, so the sum and
  the difference of a 2/0 block are taken back to them first. This decoder
  copied the sum and the difference, and the extended band came out quieter
  than Dolby's Reference Player 4.3 has it: by 0,7 to 1,7 dB on the left and
  1,3 to 6,1 dB on the right, by the stream, and by 0,00 dB in this order.
  On three 2/0 streams encoded by Dolby's encoder after the order was found,
  the right channel's extended band stood 6,5 to 24,3 dB under Dolby's
  decode before, and within 0,001 dB of it in this order.
  Clause 6.5.4 applies rematrixing "up to the lower bandwidth of the two
  channels", which this decoder passed where one channel was narrower. It says
  so of blocks without coupling, and is held to here in every block. That part
  is the clause's; it was not measured against Dolby's decoder.
- **Spectral extension noise** is left to the decoder (clause E.2.6.4.2.4),
  and oadec draws what Dolby's Reference Player 4.3 was measured to draw. The
  channel's own dither state of the block goes on from where the coefficients
  without bits left it, `x -> x * 47989 + 3`, once for every coefficient from
  the start of the extension to its end, a band with no noise blended in
  included; the noise is the new `x`, read as a signed number, over 32768 and
  times `sqrt(3)`. The centre of six 5.1 streams with spectral extension, the
  ones the rule was read off among them, stood 3,0 to 17,1 dB above its
  difference from Dolby's decode and stands 63,8 to 81,6 dB above it; that of
  `title-137-head-spx192.ec3`, opened after the rule was written down, stood at 47,4
  and stands at 71,9.
  `--no-dither` does not turn this noise off. It is drawn from the same state,
  which has then not been moved by the mantissas. Not measured: frames of fewer
  than six blocks, a long block whose `dithflag` is clear, and a dependent
  substream, whose states run on from frame to frame, so that this noise moves
  the dither of the frames after it.
- **EMDF placement.** JOC streams carry one EMDF container per frame in the
  skip field of an audio block (clause H.1); parsing the skip fields is exact,
  scanning the frame bytes for `0x5838` is not (false syncs in audio data).
## Substreams, and the programme they make

A programme of more than 5.1 channels is an independent substream carrying a
5.1-compatible downmix followed by the dependent substreams that replace and
extend it. Four clauses settle everything a decoder needs.

- **Association is bitstream position.** Clause E.1.3.1.2: "dependent
  substreams shall immediately follow the independent substream with which they
  are associated." Substream ids are assigned sequentially in that order, an
  AC-3 stream inside an Enhanced AC-3 stream is treated as independent substream
  0, and independent substream 0 is always first. Nothing is inferred from ids
  or from file order.
- **Replace or add.** Clause E.2.8.2: with `chanmape` clear, the dependent
  substream's own `acmod` and `lfeon` name its channels and those overwrite the
  matching channels of the independent substream; with `chanmape` set, the
  custom channel map names them, matching locations replace and the rest are
  additional. At most 16 channels are rendered for one programme.
- **The map.** Clause E.1.3.1.8, table E.1.4, bit 0 stored in the most
  significant bit of the 16-bit field: 0 L, 1 C, 2 R, 3 Ls, 4 Rs, 5 Lc/Rc,
  6 Lrs/Rrs, 7 Cs, 8 Ts, 9 Lsd/Rsd, 10 Lw/Rw, 11 Vhl/Vhr, 12 Vhc, 13 Lts/Rts,
  14 LFE2, 15 LFE. A pair bit stands for two adjacent coded channels, and the
  number of locations shall equal the substream's coded channel count.
- **A second programme is legal.** Clause E.2.8.3: another independent substream
  is another programme. The default is programme 0, and the rest are skipped,
  dependents included.
- **Choosing a programme.** `ProgramConfig::programme` names the programme by
  the `substreamid` of its independent substream. `None` is programme 0, the
  default of clause E.2.8.3, and its absence is not an error: a stream without
  it decodes to nothing and its frames are counted as another programme's.
  `Some(n)` is an explicit choice, `Some(0)` included; a programme asked for
  that never comes is `ProgrammeNotFound` at the end of the stream, with the
  ids that did come, ascending. A dependent substream belongs to the
  independent substream before it, whatever its own id, and frames of a
  programme not chosen reach no decoder. On the command line it is
  `--programme N` on `decode`, `compare`, `info` and `verify`; a programme the
  stream does not carry ends the run with exit 2, names the ones it does, and
  leaves no output (to standard output nothing is written, not even a header).
  The same holds without the option for `decode`, `info` and `verify` of a
  stream that carries other programmes and not programme 0: they do not let it
  pass for an empty one. `compare` finds nothing in it to compare, says so and
  exits 7, as for any stream without a decodable frame.
- **A programme whose channels change.** With `LayoutPolicy::Fixed` the
  programme keeps the channels of its first group; a group with another set is
  flagged and counted in `layout_changes`, the channels it lacks are silent and
  the ones it adds are left out. With `LayoutPolicy::Follow` each group comes
  out with its own channels, flagged where they change and counted in
  `layout_follows`, which is not a fault; a substream that leaves the programme
  is flushed at the group it is missing from, so its last frame is delivered
  without waiting for the pending window. A group that carries the same
  channels in another order is no change under either policy: dependent
  substreams that change places name the same channels, and the group is put in
  the order of the one before it. On the command line
  `decode --on-layout-change split` decodes with `Follow` and writes each
  layout to a file of its own (`docs/streaming.md`); `fixed`, and a decode to
  a file without the option, decode with `Fixed`. Under `--core-only` it is
  the core whose channels are kept, followed or end the output: a programme
  that gains or loses a dependent substream around the same core changes
  nothing there, and a core that hands channels to a dependent is a change,
  though the programme keeps them all. The verdict, the findings and the
  events of the run are of the core in this too (`program.layout_change`);
  `compare --core-only` judges its decode by the same rule;
  `verify`, which reads the programme, may find a change where the core has
  none, and none where it has one. A dependent frame that is damaged or does
  not decode is a fault of the stream under `--core-only` as without it.

**Two maps occur in the wild, and the file name does not say which.** Sweeping
the 40 eight-channel E-AC-3 tracks in one library, ten seconds from ten minutes
into each:

| `chanmap` | locations | programme | titles |
|---|---|---|---|
| 0x1a00 | Ls, Rs, Lrs/Rrs | 7.1 | 35 |
| 0xa010 | L, R, Vhl/Vhr | 5.1.2 | 5 |

Both replace two of the core's channels and add two. FFmpeg reports the same two
layouts on the same titles. A track whose file name says 7.1 is quite capable of
being 5.1.2, so the map is what to read.

A typical group, measured on a Blu-ray remux: an AC-3 5.1 core at 640 kbit/s,
2 560 bytes, immediately followed by an E-AC-3 dependent substream with
`strmtyp` 1, `substreamid` 0, `acmod` 5 (four coded channels), `lfeon` 0,
`chanmape` 1 and `chanmap` 0x1a00, 3 584 bytes. The dependent substream's Ls and
Rs replace the core's matrixed pair and its Lrs and Rrs are added, giving
L C R Ls Rs LFE Lrs Rrs.

- **Interchange order is the order of the WAVE mask bits**, which is why the
  rear pair comes out before the side pair: BL 0x10 and BR 0x20 before SL 0x200
  and SR 0x400, giving FL FR FC LFE BL BR SL SR and mask 0x63f. That is FFmpeg's
  order for the same stream. Deriving the order from the mask rather than from a
  second table is what stops the two disagreeing.
- **Release must be keyed on the frame group, not on arrival.** Each substream
  has its own decoder, and enhanced coupling makes a decoder hold a frame back
  while transient pre-noise processing holds samples back. A substream using
  either releases a group later than one that does not, so pairing whatever came
  out of one decoder with whatever came out of another misaligns the programme
  as soon as an encoder switches a tool on in the core and not in the dependent
  substream.
- **Dependent-substream `bsi` had never run on real material** before this,
  because the filter that dropped those frames sat before the frame was parsed.
  It matters more than it sounds: `Frame::parse` seeks the audio blocks to the
  bit the `bsi` ended at, so one bit wrong there misreads the whole frame, and
  the frame CRC will not catch it because the CRC is over the bytes. The check
  that settled it was bit slack, `frame_bytes * 8 - used_bits`: on the
  extract of a Dolby Digital Plus 7.1 track the dependent substream leaves 18 to 1 281 bits unread over 1 875
  frames, and the floor of exactly 18 is the mandatory `auxdatae` and error
  check that closes every frame.

- **EMDF has two legal homes.** Annex H clause H.1 says the container "may be
  carried within an AC-3 or Enhanced AC-3 syncframe using one of the reserved
  data spaces ... for example the auxdata field located at the end of the
  syncframe, or the skip fields present at the end of each audio block". TS
  103 420 clause 8.2 narrows it for object audio: with dependent substreams
  present, the container carrying OAMD and JOC is in the **last dependent
  substream**. `auxdata` is read structurally -- `auxdatae` 18 bits from the end
  of the frame, `auxdatal` in the 14 before it, the user data ending where
  `auxdatal` begins -- and never scanned for. No stream measured so far carries
  any: 0 frames with auxiliary user bits across the corpus.

- **JOC object rendering from a 7.1 programme.** Five short E-AC-3 JOC
  samples with a dependent substream and `dmx_config` 1 were rendered to
  7.1.4 and compared with Dolby's consumer renderer. Four had a difference of
  at most −100 dBFS on every loudspeaker channel. The lowest loudspeaker SNR
  on the fifth was 59.9 dB.

- **Coded channel order** is table 4.3 (`L C R Ls Rs`, LFE last); the WAVE
  and FFmpeg order is `L R C LFE Ls Rs`.

## Enhanced coupling: four documents, two different tools

ETSI TS 102 366 **V1.4.1** clause E.2.5.5 has three subclauses and reduces
the whole tool to one line,

```
chmant[ch][bin] = ecplmant[bin] * ampbnd[ch][sbnd];
```

with no carrier reconstruction and no angle, and its audblk table prints the
coordinate field as `reserved ... 9 x (necplbnd - 1)`.

ETSI TS 102 366 **V1.2.1** clause E.2.5.5, ATSC **A/52:2012** and
**A/52:2018** clause E.3.5.5 carry four subclauses and a complex process:
reconstruct a non-aliased carrier `Z[k]` from the previous, current and next
blocks, rotate it per band by `ecplangle`, de-correlate it per bin by
`ecplchaos`, then project back. They name the fields and loop them over every
band, `9 x necplbnd`. The three agree on the process; V1.4.1 is the odd one
out, and it is nine bits short.

**What Dolby does.** Rewriting a real stream's standard coupling as enhanced
coupling (`oadec eac3-ecpl-inject`, see `docs/evidence/2026-09-09-b.md`) makes
the question answerable. Two streams were built from the same source, one with
every `ecplangle` and `ecplchaos` zero and one with a full spread of both:

- the Dolby Encoding Engine 5.2.1 `ddp_decode` filter returns **bit-identical**
  audio for the two;
- Dolby Reference Player 3.2.0 returns **bit-identical** audio for the two;
- Plex's EasyAudioEncoder, the licensed Dolby engine its transcoder is built
  against, returns **bit-identical** audio for the two.

Neither Dolby decoder implements the angle or the chaos. oadec therefore
follows the amplitude-only reading by default, which is what the ETSI V1.4.1
text describes, and `--ecpl-spec` selects the full process of V1.2.1 and the
ATSC editions (below: "Two profiles, measured apart"). The parser
always reads `9 x necplbnd`, because that is the field the encoder wrote and
V1.4.1's count would desynchronise the block.

- **Enhanced coupling amplitudes.** `ecplamp == 31` is minus infinity;
  otherwise `ecplampmanttab / 32` shifted down by `ecplampexptab` (table
  E3.10), giving 0 dB to -45,01 dB in roughly 1,5 dB steps.
- **The sub-band tables line up.** `ecplsubbndtab[4 + k] = 37 + 12k`, exactly
  the standard coupling grid `37 + 12*cplbegf`, and `ecplsubbndtab[ecplendf +
  7]` is `37 + 12*(cplendf + 3)`. A stream can therefore be moved from one
  tool to the other without touching an exponent or a mantissa.
- **The overlap-add of clause E.3.5.5.1 step 3 is printed without a factor
  two.** The main body's overlap-add (clause 6.9.4) carries it. Measured: as
  printed, a unit-amplitude zero-angle channel comes back at exactly
  0.500000 of the coupling channel, 6,02 dB down. oadec applies the factor,
  and `ecpl::tests::unit_amplitude_and_zero_angle_return_the_carrier` pins it.
- **The angle interpolation of clause E.3.5.5.3 indexes two different
  arrays** under one name: `angle[ch][bnd]` is read while `angle[ch][bin]` is
  written, and the bin indices are relative to the start of the region. Read
  as one array the band values would be overwritten before they are used.
- **The text says nothing where the interpolation has one band.** With
  `ecplangleintrp` set and a single band, the pseudo-code skips its loop and
  then reads `y` and `slope` before anything has set them. oadec, and the
  reference below, hold the band angle flat over the band.
- **The interpolation's bin index starts absolute and continues relative.**
  It is set to `ecplsubbndtab[ecpl_begin_subbnd]` and then, inside the first
  band, to `nbins_prev/2 - 1` and `count`. The first assignment only counts
  where the first band is one bin wide, which never happens: every band is a
  run of six- or twelve-bin sub-bands, so every band is even, and the
  odd-width branches of the interpolation are unreachable too.
- **Table 6.33 prints the window to five decimals.** The text gives no other
  form of it. oadec uses the Kaiser-Bessel-derived window with alpha 5, which
  rounds to every one of the 256 printed entries; the reference checks that
  and uses the same window, since the printed table alone caps an agreement
  at about 100 dB.

### Two profiles, measured apart

The default reading and `--ecpl-spec` answer two different questions, and a
measurement of one is no evidence for the other.

**The full reading (`--ecpl-spec`) against the text.** Its source is ATSC
A/52:2018 clause E.3.5.5 (`A52-2018.pdf`, 1 919 274 bytes, SHA-256
`4580b631f5ac1aafdd31034f28d5fc9c29bce72a3d3f6367e3d9746906e0ffa1`).
`tools/ecpl_reference.py` is an independent reference written from that text
with numpy, nothing taken from this crate: the inverse transform of clause
7.9.4.1 steps 1 to 5, the carrier, the amplitudes, the angle interpolation
and the products, as the pseudo-code writes them. It takes a case file of
syntax elements, the random values of clause E.3.5.5.3 from a stated
generator or from a file, and the test `tests/ecpl_reference.rs` feeds the
decoder the same values through a test hook (`Synth::with_random_values`; the
decoder's own source is not touched). Fifteen cases cover angle codes 0 to 63
flat, interpolated and across +/-pi, amplitude codes 0 to 31, chaos codes 0
to 7 with and without a transient, 1 to 22 bands, merged bands, a first
coupled channel that is not channel 0, enhanced coupling switching off and
on, and the end of the stream. Measured: within 151,7 to 152,7 dB of every case
against the f32 answers kept in the repository (their rounding floor) and
268,9 to 282,9 dB against the reference's f64 answers.

**A/52:2018 and ETSI TS 102 366 V1.2.1 are not word for word the same.** Set
side by side, clause E.3.5.5 and clause E.2.5.5 differ in wording and layout
and in exactly two lines of pseudo-code, both signs of the chaos term:

| | ATSC A/52:2018 E.3.5.5 | ETSI TS 102 366 V1.2.1 E.2.5.5 |
|---|---|---|
| amplitude (.2) | `ampbnd[ch][bnd] *= 1 + 0.38 * chaos[ch][bnd];` | `ampbnd[ch][bnd] *= 1 - 0,38 * chaos[ch][bnd];` |
| angle (.3) | `angle[ch][bin] += chaos[ch][bin] * rand[ch][bin];` | `angle[ch][bin] += -chaos[ch][bin] * rand[ch][bin];` |

Everything else agrees: the tables of amplitudes, angles and chaos (E3.10 to
E3.12), the 256 printed values of the window (Table 7.33 and Table 6.33), the
`1/N` of the transform of step 5, and the overlap-add of step 3, printed
without the factor two in both. The chaos table runs from 0 to -1, so
A/52:2018 lowers the amplitude, to 0,62 at code 7, and V1.2.1 raises it, to
1,38; the angle signs agree in distribution, since the random values are
symmetric, and only a given sequence tells them apart. The full reading
follows A/52:2018, which is what the code did from the start; for a while it
followed V1.2.1, and the commits that did so and undid it stand apart in the
history. The reference reads either printing (`text a52-2018|ts102366-v121`).
A/52:2012 was not compared.

Held to the text, the full reading changed in one place:

- **Every channel draws its own transient values.** `rand_trans` "must be
  unique for each band [bnd] and channel [ch]" in both editions; one value
  per band had been shared by every channel. Now every coupled channel after
  the first draws one per band and block, a transient in it or not, so the
  draws have a fixed order the reference can follow.

A second fix is in the decoder, not the clause: a whole frame without
enhanced coupling (standard coupling, or a concealed frame) did not tell the
synthesis that the next enhanced block's predecessor is zero, so the last
enhanced block before it stood in. A stream that switches the tool off and on
at frame boundaries, with a concealed frame in it, is now decoded bit for bit
as the synthesis run block by block over the whole stream.

How much the chaos de-correlates, measured on the reference (two channels of
the same carrier and codes, 22 bands, 320 blocks over eight seeds; mean
correlation, a statistic rather than a requirement of any one block):

| chaos code | amplitude | correlation, no transient | with a transient |
|---:|---:|---:|---:|
| 0 | 1,000 | 1,000 | 1,000 |
| 1 | 0,946 | 0,967 | 0,967 |
| 2 | 0,891 | 0,870 | 0,873 |
| 3 | 0,837 | 0,721 | 0,728 |
| 4 | 0,783 | 0,538 | 0,548 |
| 5 | 0,729 | 0,342 | 0,354 |
| 6 | 0,674 | 0,155 | 0,166 |
| 7 | 0,620 | -0,005 | 0,003 |

(The amplitude column applies without a transient only.) There is no
unconditional conservation of power to look for: the clause scales the
amplitude and rotates each bin, and the projection back onto the real
transform drops what the rotation moves out of it.

**The default reading against Dolby's decoder.** Measured again with the
Reference Player's `dlbac3dec` element (`drc-suppress=true
drc-mode=custom-0 drop-delay=true`) on `title-137-head-aht384.ec3` converted three
ways by `eac3-ecpl-inject --plan`: every angle and chaos code zero, every
code of both spread over the channels and bands, and one amplitude code a
frame (0 to 31 in turn, angle and chaos zero). The first two decode to the
**same bytes** in Dolby's element, as they did in 2026-09, and in oadec's
default reading; each decode repeated gives the same bytes again.

Over the coupling band (10,2 to 18,1 kHz), per amplitude code and channel,
the default reading is not as close to Dolby as the standard coupling of the
same stream is over the same frames everywhere: of the 128 pairs of 32 codes
and the four coupled channels, 50 come out lower, by up to 4,0 dB, the worst
in Rs at codes 8 and 9. The
figures are low on both sides, 3 to 5 dB in L and R under standard coupling,
because Dolby's decoder writes `a X + b D(X)` for a coupled coefficient (the
decorrelation row of the conformance matrix), and the default reading leaves
`X` alone. The fitted gain of Dolby's coupled channels on oadec's is 0,45 to
1,00 depending on the code, lowest at codes 8 to 13 and 1,00 at code 31,
where the coupled channels are silent: Dolby decorrelates enhanced coupled
channels too, and by an amount that varies with the amplitude code, which
`--decorrelate` does not model (it does not touch an enhanced coupling block,
and the table does not move with it). The centre channel, which the
conversion does not touch at all, comes out lower in 24 of its 32 buckets, by
up to 2,4 dB, so differences of that size are the measurement's own; two
pairs of the 50 are beyond it
(`docs/audit/evidence/round-4-2026-11/p3-ecpl-two-profiles.json`).

**What Dolby's decoder does beyond the amplitude is, as far as it was
measured, not enhanced coupling's.** Written twice from the same frames, once
as enhanced coupling with one amplitude code a frame and once as standard
coupling whose coordinates have the values of those amplitudes
(`eac3-ecpl-inject --plan` with `target standard`, every code of table E3.10
being a standard coordinate exactly, and `seed zero`, which gives both the
same dither seed), a stream decodes to the same bytes in `dlbac3dec`: on 13
carriers of Dolby's encoder, FFmpeg and TotalCode Studio, 2/0 and 5.1, 128 to
640 kbit/s, with and without the hybrid transform on the coupling channel.
Ten of the 13 were made for the measurement, from six independent sources;
one is the clip above, and two are library streams whose independence from it
is not verified. Angle, chaos, the angle interpolation and the transient flag
are not read. The twin wrote one coordinate a channel then, so only
amplitudes that are the same in every band were measured. Round 7 measured
the rest with Dolby Reference Player 4.3, on carriers without Evolution data:
the twin of a plan whose amplitude differs from band to band is written with
every coupling sub-band a band of its own and one coordinate a sub-band,
nothing rounded (a band that would have to carry two amplitudes is refused,
exit 2), and stream and twin decode to the same bytes on 5 of 5 holdout
carriers; with one code a frame, on 8 of 8
(`docs/audit/evidence/round-7-2026-11/m6-ecpl-twin.json`,
`m6-ecpl-twin-m621.json`). A source that carries Evolution data is not a
carrier for this: 4.3 refuses a stream rewritten from one. The decorrelation that moves with the amplitude code
is then the one Dolby's decoder applies to every coupled channel (the
decorrelation row of the conformance matrix). A model for enhanced coupling
would be a model of that decorrelation: the experimental rule, laid over
enhanced coupling, fails the promotion criterion of `tools/ecpl_promotion.py`
on every holdout carrier, so no model is in the decoder and the default
reading stays amplitude-only
(`docs/audit/evidence/round-5-2026-11/p2-ecpl.json`).

- **A plan file sets every code the injector writes** (`eac3-ecpl-inject
  --plan`): fixed codes, every code of a table, one amplitude code a frame,
  the interpolation and transient flags, blocks that reuse the codes of the
  block before, and which frames are converted. The injector also converts
  2/0 streams now: their standard strategy opens with `phsflginu`, a bit
  enhanced coupling does not have, and leaving it in shifted every frame of
  the stereo fixture by one bit.

### The plan file of `eac3-ecpl-inject`

`oadec eac3-ecpl-inject IN.ec3 -o OUT.ec3 --plan PLAN` converts the standard
coupling of every independent frame of programme 0 into enhanced coupling,
as without `--plan`, and takes the codes it writes from the plan where the
plan names them. One directive a line; `#` starts a comment, and a blank
line is nothing:

```text
amp    walk | sweep-frames | all | <0-31>
amp    pattern <c0>,<c1>,...  # 1 to 64 amplitude codes, cycled one per block
angle  walk | sweep-frames | all | <0-63>
chaos  walk | walk:<max> | sweep-frames | all | <0-7>
interp 0 | 1 | alternate
trans  never | always | walk | alternate
reuse  every <n>          # the codes of the block before, where block % n == n - 1
frames all | every <n>    # convert the frames f with f % n == 0, copy the rest
seed   zero               # pad rewritten frames so their dither seed is zero
target enhanced | standard
```

`target standard` keeps standard coupling and writes coordinates whose
amplitudes equal the enhanced coupling codes selected by the plan. Use
`seed zero` to give the paired streams the same dither seed.

- **A code** writes that code in every band of every channel; `sweep-frames`
  writes the frame's number modulo the size of the table, one code a frame;
  `all` spreads every code of the table over the channels and bands of a
  block, moving from block to block.
- **What the plan names wins; what it leaves out the shape flags give.**
  `walk` is the walk the shape flags make: `--flat-amp` and `--flat-angle`
  set it to code 0, and `--chaos N` bounds the chaos walk, which
  `chaos walk:<max>` bounds instead. So `--flat-amp` with `amp 7` writes 7,
  and `--flat-angle` with no `angle` line writes 0. `interp` wins over
  `--interp`. A directive given twice is the last one.
- **A plan of no directive is no plan:** an empty file, or one of comments,
  writes the bytes the injector writes without `--plan`, and so does a plan
  that names every default (`amp walk`, `angle walk`, `chaos walk`,
  `trans walk`, `frames all`).
- **What is refused, by name, before anything is written (exit 2):** a plan
  file that cannot be read (its path is said), a directive the format does
  not know and a value it does not take (`plan line N: unknown directive
  ...`), and a code above the table (`plan line N: amp code 40 is above
  31`). No output file is made.

A stream written with a plan is a stream `verify` passes as clean: the test
`crates/oadec-cli/tests/cli_ecpl_plan.rs` holds the four points above, and
the three streams of the measurement against Dolby's decoder in the section
before are written again from their plans to the same bytes.

## The bit allocation where enhanced coupling begins at its lowest sub-band

With `ecplbegf` 0 the coupling channel begins at bin 13, which is band 13 of
the masking model, and the channels coupled into it end there. Standard
coupling cannot begin below bin 37, and no channel of AC-3 but the LFE ends
below band 22. So this is the one configuration that asks the excitation
function of clause 6.2.2.4 two things, and the pseudo-code of the clause
answers neither the way an encoder does:

- **The coupling channel has the low-frequency compensation.** The clause
  starts a coupling channel in the loop that has none (`begin = bndstrt`),
  which is the same thing for one that begins at band 31 or later. One that
  begins at band 13 is compensated like any other channel while its bands are
  below 22: `calc_lowcomp` runs, from zero, and the excitation is
  `max(fastleak - lowcomp, slowleak)`.
- **The last band of a channel looks at no band after it.** `calc_lowcomp`
  compares a band with the one after it. The clause leaves the comparison out
  at the last band of the LFE channel; a channel that ends at band 13 leaves
  it out at its last band as well.

Neither is in a document. Both were found on the streams of an encoder that
couples from the lowest sub-band at 64 kbit/s, stereo (MainConcept TotalCode
Studio 5.3, its Dolby Digital Plus Professional encoder). Read as the clause
prints it, 74 of the 626 frames of the first stream ended in a mantissa code
that does not exist, in a group above its range or past the end of the frame,
and the Dolby decoder read every one of them. With the first rule alone 28
frames fail, with the second alone 48, with both none, and none of the 2 879
frames of four streams: pink noise in level steps, two independent noises,
tones with a sweep, and bursts. Below 1,2 kHz, where each channel codes its
own bins, a frame of the two streams that carry no transient is then within
89 dB of the Dolby decode at the median, the channel that carries the sweep
within 68 dB; the two decodes have the same energy to 0,03 dB in every
region, and what they differ by above is the dither of the bins that got no
bits. `tools/band_compare.py` is the measurement, and
`docs/audit/evidence/engine-round-2026-11/28-coupling-from-the-lowest-band.json`
the record. The exponents and the parameters of two blocks of those streams
are kept as tests, with the pointers their mantissas are packed with
(`bitalloc::tests`).

## Transient pre-noise processing

Both ETSI clause E.2.7.2 and ATSC clause E.3.7.2 give the same pseudo-code,
and A/52 adds that "the reference decoder shall implement" it. FFmpeg parses
the fields and applies nothing.

- **The frame begins one block into the samples a decoder hands out.** The
  transient is counted from "the first decoded PCM sample contained in the
  audio frame" (clause E.2.7.1). A decoder that hands out everything its
  transforms make begins a stream with the half block the first transform
  fades in over, as oadec and FFmpeg do. The Dolby decoders drop that half
  block: the decode filter of the Dolby Encoding Engine starts 256 samples
  later for it. Their frame begins one block later in the same samples, and
  that is where the count starts. Measured on both Dolby decoders, to the
  sample: a correction ends 256 samples after `transprocloc` counted from the
  first sample oadec hands out for the frame, and on the two streams whose
  transients are sharpest the fit is 3 to 7 dB worse one sample either way.
  `tools/tpnp_fit.py` is the measurement.
- **The parameters reach forward and backward.** `transprocloc` is ten bits of
  four samples, so a frame's transient can sit up to 4 092 samples past the
  start of that frame, in a frame not decoded yet; the substitution source
  starts `2*TC1 + 2*pnlen` (up to 1 536) samples before the transient, in a
  frame already decoded. Output can only be released once no future frame can
  still rewrite it.
- **A change of layout ends the wait.** When the coded channels of a substream
  change, no later frame can rewrite the ones that wait. They come out as they
  would at the end of the stream, with their own channels and before the first
  frame of the new layout.
- **`transproclen` is measured backwards from the pre-noise**, not from the
  transient: clause E.2.3.2.23 says otherwise but the pseudo-code and clause
  E.3.7.2 agree, and the fit below is with that reading.
- **The pre-noise starts at the leading edge of the audio block before the one
  holding the transient**, so `pnlen` runs from 256 to 512 samples.
- **Both fades are raised cosines.** The clause leaves the shape open ("nearly
  any pair of constant amplitude cross-fade windows", with Hanning suggested).
  Where a correction gives way to a loud transient, the Dolby decode is the
  decode without the tool under the window, so the window can be read off it:
  a raised cosine fits to 40 and 42 dB on two streams, a straight line to 18
  and 20. The fade into a correction fits the same way where the sound before
  the transient is loud enough to tell: 33 to 37 dB against 22 to 24 on three
  streams.
- **Measured effect.** Over the corrected samples of a stream, the distance to
  the Dolby decode, in dB below it, without the tool and with it: 0,9 and
  21,8 on `title-137-head-spx192.ec3`, a 5.1 stream of Dolby's own encoder with 24
  transients; -6,1 and 29,5 on pink noise in level steps (4) and 1,9 and 26,7
  on bursts (18), both stereo at 64 kbit/s from another encoder; -1,6 and
  35,5 (5) and 2,4 and 26,0 (35) on the heads of two film tracks, stereo and
  5.1. With the correction one block early the five were 3 to 6 dB below it.
  Counted the way `tools/tpnp_window.py` counts, over the samples the tool
  changes, the first stream is 20,9 dB closer to the Dolby decode with the
  tool than without: 21,5 dB on L, 20,7 on R, 16,5 on Ls and 18,0 on Rs.
  Dolby applies the tool; FFmpeg does not.
- **What this section said until 2026-11.** That the tool brought that stream
  3 to 4 dB closer, that a straight line measured 0,3 to 0,6 dB closer than a
  raised cosine, and that the whole residual sat in the first cross-fade and
  was smallest with no fade at all, "which puts a step at the splice that
  Dolby does not have". All three were one thing: the correction was one
  block early. Two decoders whose corrections are a block apart agree where
  the two overlap, because the substitution copies the same samples either
  way; ours began where Dolby had not begun, and ended a block before the
  transient, with the loudest of the pre-noise still in place. A residual
  with a shape is a finding, and this one was written down as a property of
  the reference.

## A frame that ends inside its own tail

A frame closes with at least `auxdatae` and the error check, eighteen bits. On
`title-172` (AC-3 2.0 at 192 kbit/s) one frame in 1 875 ends three
bits inside that space. Its CRC checks, and FFmpeg, the Dolby decoder and this
one all produce audio for it that agrees to the usual dither floor: measured
against FFmpeg, frame 224 sits at 44,5 dB, its neighbours at 50,1 and 50,4.

So the frame is out of spec but perfectly decodable. Refusing it threw away
32 ms of audio that three decoders agree on, which is the wrong trade. It is
now decoded and counted separately, and `verify` still reports the file as
non-conformant. Found by sweeping 1 368 tracks out of 361 films; it was one of
two failures, and the only one that was ours.

That was a head of one track. A shelf read whole has seven tracks with such
frames, each the Turkish track of its file, two channels at 192 kbit/s: 1 472
frames of 1 565 517, from one in a track to 1 309 in the track above. Held
frame by frame against Dolby's decoder while the noise of the two is in step,
the 251 of them that can be so held stand as the frames beside them do:
93,2 dB at the least and 106,8 to 119,8 dB at the median of a track, where the
other frames are at 111,2 to 118,0 dB and their lowest tenth under 101,6 to
105,5 dB. The frames are decoded as Dolby's decoder decodes them, and the
rule says something of an encoder
(`audit/evidence/engine-round-2026-11/62-a-library-read-from-end-to-end.json`).

## A frame with a failed CRC

By default, `decode` checks a complete E-AC-3 syncframe's CRC before reading
its body, as required by ETSI TS 102 366 V1.4.1, E.2.2. The framed syntax
determines whether to conceal, even when the slot last carried AC-3. After
a failed check, a header whose identity, format and channel map match a
known slot can identify that slot even if a frame has gone missing. The
decoder otherwise uses the position in the last trustworthy access unit
where the position remains credible. A missing core does not turn its
dependent frame into a new programme group.
At a real block-count change, if the first frame of the new format is
damaged, its duration can still come from the previous trustworthy header.
When the first frames after a channel layout change are damaged, the
previous layout can persist for a few access units.
If a valid frame has already updated that substream's channels, concealment
keeps that newer layout and its decoder history.
Zero transform coefficients give 256 samples per block and let the previous
frame fade out through the shared block. A healthy core supplies overlapping
channels during a dependent substream failure, with a transition over one
block at each end. A syncframe whose own header does not read is concealed the
same way where it can be told
([below](#a-syncframe-whose-header-does-not-read)).

At the start of a stream the decoder awaits a trustworthy access unit for at
least two seconds of coded duration, within a 16 MiB input limit. A unit that
arrives in time establishes the prefix's channel layout. If the bound or end of
stream arrives first without a usable layout, the decoder keeps the healthy
frames and releases the unresolved syncframes. Their CRC failures are counted
in the default decode. The decoder then counts the samples of unresolved
starting cores without keeping their bytes. It writes that duration as silence,
up to the limit below, when a trustworthy layout becomes available. A later
unit can establish the layout if delivery has yet to open, or update it for
outputs that follow layout changes. An entirely damaged stream can produce no
audio. If a 7.1 stream starts with healthy cores and more than two seconds of
damaged dependents, a fixed-layout WAVE delivery stays at 5.1, while split
delivery writes a second file when the 7.1 layout returns. When a particular
programme or every programme is requested, a stream whose CRC failures leave
none to identify is reported with the CRC count and exits 2. An all-programmes
report includes the input's unresolved CRC failures separately from the
verdicts of the programmes it could identify. In a two-programme stream,
frequent damage after a missing second-programme core can still shorten that
programme if its slot can no longer be identified.

JOC matrices, clip gain and object metadata already read from valid frames hold
through a concealed carrier. It supplies no metadata events. An initial run of
concealed carriers takes its place on the object timeline, up to the limit
below. Once usable JOC and OAMD describe the programme, object audio begins
with silence for that interval and fades in over its first block. Without a
usable programme, object output ends with an error.

**The silence has a limit.** A syncframe can be eight bytes long and stand for
1 536 samples, so a small damaged file used to become an output of any length:
1 000 such frames between four sound ones, 15 168 bytes, gave 32 seconds of
silence and 115 MB of DAMF. A decode now writes 4.002 seconds of silence for
damaged frames, once in a stream and at the rate of the output, whatever a
damaged frame says of its own, and 16 samples more for each byte of the
independent syncframes it conceals. A syncframe of six blocks and 96 bytes,
24 kbit/s at 48 kHz, pays for itself, so the limit is met by frames below any
bit rate a programme has. A frame group past it is left out:

- The first frame group of a programme is always written, once in a stream: the
  output begins with it, and at its sampling frequency. Past the limit it adds
  1 536 samples at most.
- Only a group that is silence can be. A group stays where a sound dependent
  substream gives the output a channel; with `--core-only` the core alone
  counts.
- A concealed syncframe after a sound one can have the end of the sound in it.
  A group with a sample in its channels that is not zero stays where the limit
  is used up too, as long as the bytes of the run of sound independent
  syncframes before it gave 16 samples each for it. 96 bytes are enough for one
  group of six blocks. Where a dependent substream has sound too and ends after
  the core, the run pays twice, and a core of 96 bytes behind a used up limit
  loses the end of the second.
- Behind silence, before the group or left out there, such a sample keeps no
  group: with silence put between the two it is not the end of the sound any
  more, but a piece of it on its own. At 48 kHz that is 5.3 ms, the overlap of
  its last block, or more with transient pre-noise processing, which reaches
  further back; it is never more than the 32 ms of the group.
- The groups after it are what they were without the limit, to the bit. The
  silence before the first layout is cut to the sample.
- Where a stream of several programmes begins damaged, a syncframe past the
  first 4.002 seconds that two of them could count gives nothing for its bytes:
  the silence at the beginning can then be shorter than the bytes would allow.
- What is left of the 4.002 seconds goes on where the sampling frequency
  changes. Under `--programme all` each programme has its own.
- The JOC sequence counter is taken over the groups left out, so they are no
  missing part, and `--fill-missing` puts nothing in their place.

The output is then shorter than the stream says. The decode counts the samples
(`program.silence_left_out`, and `silence_left_out_samples` in the JSON
report), `delivery.length.exact` is false, and it exits 7:

```text
integrity: 1000 CRC failures, 1000 E-AC-3 syncframes concealed after CRC failure, 1216512 samples of silence left out, more than the damaged E-AC-3 syncframes have room for
```

`info`, `verify` and a `compare` of the audio count every frame, and so does a
`ProgramDecoder` that was given no `SilenceAllowance`. `compare --metadata`
reads a stream as `decode --format damf --metadata-only` does, with the limit.

`decode --on-crc-error decode` reads the body even when the checksum fails,
as in 0.19.0. A decode that delivers output with CRC failures reports them and
exits 7 under either policy. The option applies to E-AC-3 syncframes and
leaves AC-3 output byte-for-byte identical. `verify`, `info`, `oamd` and
`emdf` inspect the coded stream so they can report what it contains.
`compare` keeps the 0.19.0 decode policy for its PCM comparison. The
`verify --census` option applies to TrueHD.

## A syncframe whose header does not read

A damaged sync word, a reserved stream type or a wrong frame size used to cost
more than the frame: its bytes were skipped, the programme became shorter by
its duration, and a size too large took sound frames with it. By default,
`decode` now keeps the place of such a syncframe where the stream proves that
it is one. It is concealed as a frame with a failed CRC is, and the output is
the one the same stream gives when nothing but the checksums of those frames
is wrong.

The proof goes by the last access unit whose syncframes were all sound, which
says what substream comes next, with what format, channel map and size. There
are two kinds:

- **The body.** The CRC of a syncframe covers its header, all but the sync
  word. If it holds with the header of the expected place in front of the
  bytes as they came, the bytes are that frame. The size is one the substream
  has had, or the distance to a frame that stands by itself, and at least 16
  bytes: the fields an E-AC-3 syncframe cannot be without take 14 (ETSI TS 102
  366, clause E.1.2), and a header of eight bytes is proof only of as many
  bytes of the frame's own, which must not all be of one value. The levels in
  the last bytes of such a header are taken as they came, as they have been, or
  as they are in the next sound frame of the substream. The frames proved so
  must reach from the damage to the next such frame, or to the end of the
  stream, and in one way only.
- **The place.** Where the bodies are overwritten too, the sizes have to say
  it: every substream is E-AC-3, the last eight access units or more had the
  same sizes, and the first sound frame after the damage is exactly as far
  away as the frames that belong before it are long, and is the one that comes
  after them, in its size, format and channel map. The access unit the damage
  begins in must have gone as the others until then, and the next sound frame
  after that one must be of the substream and the format that comes next, or
  the stream must end with that access unit. So a splice of two streams whose
  frames are as long as each other is not taken for damage within one. This
  holds for damage of up to two seconds, and one access unit
  more at each end, whose frames may be damaged in part. Where the core is
  AC-3 and has one E-AC-3 dependent, only that dependent is told by its place:
  the core before it and the core after it have to be sound, all of them of
  the sizes of the last eight access units or more, and the damage exactly as
  long as the dependent. If that core is as long as its dependent, the next
  sound dependent has to come as well, since the frames after the damage may be
  those of a stream of AC-3 alone.

Otherwise the bytes are skipped as before, and no frame is made of them. So it
is with the first access unit of a stream, with a stream of AC-3 alone, with a
damaged AC-3 core (its E-AC-3 dependents are recovered), and with a frame
damaged in its header and its body where the sizes vary, or where one sound
frame after it more damage begins that is longer than eight access units. Bytes
inserted into a steady stream that are exactly as long as its next frames
cannot be told from frames overwritten, and count as such; inserted bytes that
carry a valid header of their own are a frame to the framer, as they were.

A sound syncframe is also no longer given up because no sync word follows it,
once the first access unit is known (a sync word in front of bytes of one value
is no such frame, though it can read as one of AC-3 whose checksums hold), nor
are sound frames because a damaged size before them reaches past the end of the
stream. A core that is kept so may lack its dependent. The channels it does not
carry are silent, and that is counted as a change of the layout
(`program.layout_change`), at which `--on-layout-change split` begins a part. A
decode to standard output, which ends at such a change, goes on past an access
unit with damage behind one of its frames, or in the header of one, if it has a
dependent less or more than the first and its core has the channels of the
first core. It ends at an access unit whose core has others, damaged or not,
and at the next that differs without damage. It also ends, as it did, where a
dependent is dropped whose sync word still stands behind the core: one with a
few bytes missing from its body, or one damaged in its header and its body
before the frame sizes have been steady for eight access units.

A frame whose header reads and whose CRC fails is what the header says, unless
its body proves another size, or another place: a header damaged into one of
AC-3, of another stream type and format or of the frame of another programme
does not take the frame from its own. Where the body is damaged as well, the
place proves this of a frame as long as the one that belongs there, if a sound
frame has that place again after it and none of the eight access units that
follow has a sound frame at another. In a stream of E-AC-3 alone, a frame that
reads as AC-3 and whose CRC fails is taken for one only where the next sound
frame is of AC-3. Otherwise it has the place that comes next if a frame there
has been as long; if not, it is skipped where a sound frame of E-AC-3 follows
within 64 KiB, and what its header says where none does.

Each such frame counts as one sync error and as skipped bytes of its size, and
not as a failed CRC; the decode says how many were concealed and exits 7:

```text
integrity: 1 sync errors, 1792 bytes skipped, 1 E-AC-3 syncframes concealed whose header does not read
```

The changed header goes into the checksum and nowhere else: no byte of the
stream is repaired, and nothing of the frame is decoded. `decode
--on-crc-error decode`, `verify`, `info`, `oamd`, `emdf` and `compare` cut the
stream as they always did.

## A stream that does not begin with a syncframe

A recording can begin inside a frame. Such a stream is one of the AC-3 family if
frames follow each other in its first 64 KiB: four of them, each with a header
that reads and the next sync word where it ends, or fewer that end with the
stream itself, but not one alone. A sync word is two bytes and stands in any 64
KiB by chance, so it says nothing by itself, but for one at the very first byte,
which is enough. A TrueHD stream is looked for first, and an MP4 file is no such
stream: its frames are not one run of bytes, and a track of it is read by its
list of samples ([`mp4.md`](mp4.md)). The bytes before the first frame are
skipped and told (`frame.sync` and `frame.skipped`, exit 7), of a file as of a
pipe, and the output is that of the stream from its first whole frame on; a
render from standard input can differ where 64 MiB of damage come first
([`streaming.md`](streaming.md#a-render-from-standard-input)). Up to 0.21.0 a
stream had to begin with the sync word, and any other was refused (exit 2).

## A change of the sampling frequency

A stream may be two streams laid end to end, and the second may have another
sampling frequency. The two have no sample in common, and no output of one
rate holds both, so the first ends where the second begins:

- the decoder is finished there as at the end of the stream, and a new one
  takes what follows. Neither the overlap, the dither, the frame a tool looks
  ahead to nor the matrices of the objects reach across; the frame groups are
  numbered through.
- a decode to samples ends there with exit 7, to a file and to standard output,
  under `--on-layout-change stop` and `fixed` and without the option; the file
  is partial then ([`output.md`](output.md)). An object
  output (DAMF, ADM, `--render`) ends there, exit 7, and is partial too.
- `split` goes on in the next part, at the new rate. As with a change of the
  channels that it follows, nothing of what it wrote is wrong: the change is an
  event of the run (`config_change`) and no finding, and the run exits 0 where
  nothing else is wrong. The new decoder begins with its own delay, so
  `--drop-decoder-delay` leaves 256 samples out of the new part too, as it does
  where the channels of the core change, at which the overlap is given up.
- `verify` files `program.rate_change`, an error, at the byte the new rate
  begins, and the duration `verify` and `info` give is that of each part at
  its own rate.

Only a frame of the independent substream that is whole and whose checksum
holds changes the rate. A frame whose CRC fails or whose header does not read
may say another one because the damage is there, and it changes nothing; the
frames that follow say what is so. The price is paid at a change whose first
frame is damaged: that frame belongs to the part before, and the change is at
the next.

The first frame of a stream is the exception, because the output begins with
it. Where its checksum fails and it is decoded all the same (AC-3 under either
policy, E-AC-3 under `--on-crc-error decode`, and `verify`, which decodes every
frame), the output has the rate that frame says, and the first sound frame that
says another ends it. So where nothing but the damage made the rate wrong, a
stream of one rate is written as that one frame, at the wrong rate, and the run
stops there with exit 7; `split` leaves the frame a part of its own and writes
the rest at its rate. Under the default policy a damaged first frame of E-AC-3
is concealed at the rate of the stream, and nothing changes. A stream of which
no frame of the new rate is sound has no change of rate: its damaged frames
stay in the part they are in, and the run exits 7 for them.

Measured (round 19) on streams made for it: tones encoded with FFmpeg at 48,
44.1 and 32 kHz as AC-3, E-AC-3 stereo and 5.1, and E-AC-3 with JOC payloads
put in, joined in the six orders two rates have. Decoded from a file and from a
pipe, under every value of the option and without it, with `--core-only` and
`--decorrelate` too, each part is byte for byte what its frames alone decode
to, and so are the DAMF set, the ADM file and the 5.1 render of the part before
the change. Before, all of these but the render, which did end there, wrote one
file at the first rate, every sample of the second part at the wrong speed, and
exited 0. The tests are `crates/oadec-cli/tests/cli_rate_change.rs`.

## A frame that will not decode

A frame of the independent substream that will not decode keeps its place. A
frame of silence is written for it, within
[the limit silence has](#a-frame-with-a-failed-crc), so a decode is as long as its stream and
what follows the frame is where it belongs in time. The silence is a frame of
coefficients that are all zero, taken through the transform like any other:
the frame before it fades out over the block the two share, and the frame
after it fades in over its first. It is what a TrueHD access unit that does
not decode gets (`docs/truehd.md`), and for the same reason.

The frame is counted, `frame.decode`, and its checksum is still read when the
decoder tried to read the body. A syntax error and a failed checksum are
reported as separate findings. Its level, downmix and coding tools are not counted, and the
metadata container that went with its audio is not a second loss: over the
frame the matrices of the frame before hold, and the objects are as long as
the stream. A decode says what it wrote, and exits 7:

```text
Concealed:         2 frames of silence (64.0 ms) where one would not decode, the first frame 212896
```

A frame of a dependent substream that will not decode is left out of its
group, as it was: the programme falls back on its core there, which is the
better audio. It is counted as `substream.decode`, and as `substream.crc` too
when its checksum fails. An object output or a render made with
`--on-crc-error decode` counts both as well, and `emdf` and `oamd` count the
failed checksum of a frame of either kind that they cannot parse.

Until this a frame that would not decode was left out of what was written. A
shelf of a library read whole had three such frames in two tracks: two side
by side whose second checksum fails, and one with both checksums right and a
group of three-level mantissas whose code is above 26, which the standard
gives no meaning and which FFmpeg and Dolby's decoder decode. The decode of
each track came out 1536 samples a frame shorter than its stream, and
everything after the frame that much early, where the two others write 1536
samples for every frame. Decoded again, each track has the frames of its
file, stands where FFmpeg's decode stands along its whole length, and is
sample for sample what it was: the same before the first such frame, and
after each the same a frame later
(`audit/evidence/engine-round-2026-11/63-a-frame-that-will-not-decode-keeps-its-place.json`).
What Dolby's decoder writes in the place of a frame it cannot decode is not
silence: something of its own in the first of the two frames side by side,
and the same again in the second. It was measured and is not followed, as its
repeating of the last good access unit of a TrueHD stream is not.

## A mantissa code above its range

Five of the quantisers have codes the standard gives no meaning (clauses
6.3.3 and 6.3.5). Three 3-level mantissas share a group of five bits, which
is 0 to 26 and can say 27 to 31; three 5-level ones a group of seven bits, 0
to 124; two 11-level ones a group of seven bits, 0 to 120; and a 7-level and
a 15-level mantissa have the codes 7 and 15 to spare. An encoder has no
reason to write one, and a frame with one was refused.

One track of a library has such a frame. Its audio blocks run into the bits
that close the frame, as those of 1 309 other frames of the track do, and the
last group of 3-level mantissas of its last block is read from there: 27. Its
checksums are right, and FFmpeg and Dolby's decoder decode it. Refused, it
cost the track a frame, and with the frame the step of the noise this decoder
draws with Dolby's: from that frame to the end of the track the two stood at
55,0 dB where they had stood at 118,0.

What Dolby's decoder makes of such a code was measured on a frame of a clean
stream. A group or a code of each quantiser in the middle of the frame was
written over with each of the seventeen codes above a range in turn, and the
checksums made right again. A decode is linear in a mantissa, so a decode
with nothing in the mantissas of the code and one with 1 in each of them give
every other, and the values that bring the frame nearest to Dolby's decode
are the values Dolby's decoder gave them. For every one of the seventeen it
is the top level of the quantiser in every mantissa of the code: 2/3 three
times, 4/5 three times, 6/7, 10/11 twice, 14/15. With those values the frame
stands against Dolby's decode at 128,7 dB, where the frames before it stand
at 127,5. FFmpeg takes the code apart as it stands and gets levels no
quantiser has, 4/3 for the first mantissa of a 3-level group, and nothing for
the two codes that are one mantissa.

This decoder reads a code above its range as the highest of the range, which
comes to the same, and says among the coding tools of the stream that it has
one (`mantissa-code-above-range`). It is no finding of a rule: the one frame
seen with one ends inside its tail, and is a finding of that. The track now
decodes with every frame in its place, and stands against Dolby's decode at
118,5 dB at the median from its first frame to its last, its 1 310 frames
that end inside their tail at 108,5
(`audit/evidence/engine-round-2026-11/64-mantissa-codes-above-their-range.json`).

## What a frame breaks of the constraints on an encoder

ETSI TS 102 366 says of many elements that an encoder "shall not" code them
one way, and a decoder can still read a frame that does: an exponent strategy
of reuse in block 0 (clauses 4.4.3.21 to 4.4.3.23), coupling with one channel
in it (clause 4.5, item 5), exponents reused after the bins they cover moved
(clause 4.5, item 6). The parser goes past such a place as a decoder has to,
with what it holds from the block before or from nothing, and it now records
each place it goes past (`oadec_eac3::Breach`). `verify` files every one under
a rule of its own, at the frame and substream it is in:

| Rule | What breaks it | Clauses |
|---|---|---|
| `audblk.exponent_reuse` | an exponent strategy of reuse with no exponents to reuse: a channel's or the LFE channel's in block 0, the coupling channel's in block 0 or where coupling begins | 4.4.3.21 to 4.4.3.23; 4.5, items 3 and 4 |
| `audblk.parameter_reuse` | `cplstre`, `rematstr`, `baie`, `snroffste` or `deltbae` of reuse in block 0; `cplcoe`, `cplleake` or `cpldeltbae` of reuse where coupling, or the channel in it, begins | 4.4.3.7, .14, .19, .30, .36, .44, .48, .49 |
| `audblk.reuse_after_change` | a channel's exponents reused after its end mantissa moved, the coupling channel's after the coupling range moved, the rematrixing flags after their number changed | 4.5, item 6 |
| `audblk.coupling_channels` | coupling in a 1/0 or 1+1 frame, or with fewer than two channels in it | 4.5, item 5 |
| `audblk.spx_region` | spectral extension that has no region to copy from (`spxstrtf` at or above the begin) or none to fill (the end at or below the begin) | E.1.3.3.4 to E.1.3.3.6, E.2.6.4.1 |
| `audblk.delta_reserved` | a delta bit allocation code of 3 | 4.4.3.48, 4.4.3.49, Table 4.11 |
| `audblk.delta_range` | delta segments that reach past the fifty bands | 6.2.2.6; 6.10.2, items 15 and 16 |
| `bsi.dialnorm_reserved` | a `dialnorm` or `dialnorm2` of 0, which a decoder takes as -31 dB | 4.4.2.8, 4.4.2.16 |
| `audfrm.unused_flag` (information) | `ahte`, `transproce`, `spxattene` or `frmfgaincode` set in a frame that does not use the tool | E.1.3.2.2, .4, .8, .11 |
| `frame.five_eighths` | AC-3: the syncinfo, the bsi and blocks 0 and 1 past the first five eighths of the frame, or the mantissas of block 5, the auxiliary data the frame declares and the error check over the last three eighths | 4.5, items 1 and 2; 6.10.1, Table 6.34 |
| `substream.order` | a stream that does not begin with independent substream 0, an independent or a dependent substream out of the order of its ids, a dependent substream after one converted from AC-3 | E.1.3.1.1, E.1.3.1.2 |
| `substream.alignment` | an independent substream after 0 with another block count or sample rate | E.1.3.1.2 |
| `emdf.payload_frequency` | more than one Object Audio Metadata or JOC payload in a frame; of two JOC payloads a decode uses the first | TS 103 420, 8.2 and Table 55 |
| `disc.bd_primary` (an error, under `--require-disc bd` alone) | a stream no Blu-ray Disc takes as primary audio: Dolby Digital over 640 kbit/s or 5.1, Dolby Digital Plus over 4.736 Mbit/s or 7.1, a sample rate other than 48 kHz | BDA white paper 2.5, 3.4.1, Figure 3-4 |
| `disc.bd_secondary` (an error, under `--require-profile bd-secondary` alone) | a stream no Blu-ray Disc takes as secondary audio: Dolby Digital, or Dolby Digital Plus over 256 kbit/s or 5.1, a sample rate other than 48 kHz | BDA white paper 2.5, 3.4.2, Figure 3-5 |
| `profile.atsc` (an error, under `--require-profile atsc` alone) | an access unit without six blocks of every substream, counted, in frames of fewer than six blocks, from the first frame with `convsync` set, or one that opens at a syncframe of stream type 2 | A/52:2018, Annex G, 3.3 |
| `profile.cmaf` (an error, under `--require-profile cmaf` alone) | what an ATSC access unit breaks, as a CMAF sample; syncframes before the first sample; a sample of frames of fewer than six blocks that does not open with `convsync` set; a parameter that changes; a substream other than independent and dependent substream 0, or of type 2; acmod 0; another `bsid`, block count, sample rate than J allows; over 3024 kbit/s | TS 102 366 V1.4.1, J.1.4.1, J.1.5, J.3, F.1 |

All are warnings but the information one, the disc and the profiles
(below): none changes the
exit code of `verify` or of a delivery, and `--fail-on warning` makes them
count. The
substream order is followed from the headers alone; the payloads are counted
in the pass over the skip fields. `oadec au FILE --index N` prints frame `N`
field by field with what it breaks, under the same rules.

Each rule rests on a clause that says "shall" of the element, and on what a
census of real streams found. The 80 AC-3 and E-AC-3 streams of the corpus
were read whole, and every AC-3 and E-AC-3 track of a library from its first
frames (the heads of 1146 tracks, 4,901,304 frames) and 6
tracks whole (1,175,381 frames): three frames broke a rule, all of them `frame.five_eighths`: AC-3 frames whose CRCs hold, between frames that keep to the clause, two with blocks 0 and 1 past the five eighths and one with the mantissas of block 5 over the three eighths. Their encoders wrote them so, and the rule stays a warning. Nothing else a report says
changed, and no exit code did
(`audit/evidence/round-10-2026-12/i4-eac3-rule-census.json`).

Where the documents disagree, both readings are taken as valid and a rule
fires only on a stream that breaks both: none of these rules turns on one of
the differences between V1.2.1 and V1.4.1 of TS 102 366 and A/52:2018. Two
readings were chosen with care:

- Item 2 of clause 4.5 puts the mantissas of block 5, the auxiliary data and
  the error check in the last three eighths of the frame. The auxiliary data
  can be every bit the blocks leave (`auxbits`, which makes the item say that
  block 5's mantissas begin at the five-eighths point or after it) or the
  data `auxdatal` declares. A frame breaks the item where it breaks both,
  which is where the mantissas of block 5, the declared data with `auxdatal`
  and `auxdatae`, and the error check take more than three eighths. The
  first reading alone would name every frame of an encoder that leaves its
  spare bits after block 5, `oadec-synth`'s among them, and two tracks of the
  census; the one frame of the census that breaks the item breaks both.
- A mantissa code above its range is still no finding of a rule (above): it
  is read as the top of the range, as Dolby's decoder reads it.

Not checked, because no clause says it of the element or because it is
inferred and not stated: spectral extension with no channel in it, a delta
bit allocation reused after the bins it covers moved, coupling coordinates
reused after the band structure changed.

What a disc allows is judged when a run asks, as it is of a TrueHD stream:
`verify --require-disc bd` holds the stream to Figure 3-4 of the BDA white
paper, and files what breaks it under `disc.bd_primary`, an error. The rate
is the stream's, every substream of every programme, as TS 102 366 F.6.2.2
sums it: the rate of each syncframe, its bytes over the time its own blocks
decode to, summed from one syncframe that opens a frame (an AC-3 one, or
independent substream 0) to the next. Before round 11 the bytes of the frame
were taken over the time the first decodes to, which is the same where every
syncframe has the blocks of the first, as in every stream measured. A frame
a finding names is counted in these frames, from 0, where the reasons of a
profile (below) count syncframes. A stream with a syncframe of
E-AC-3 is Dolby Digital Plus. The channels are the programme's, the LFE
channel among them. `hddvd` and `dvda` are refused for this family; the
secondary audio stream of Figure 3-5 is a profile (below). Of
the 807 tracks of the census run with `--require-disc bd`, three break
Figure 3-4, all AC-3 2/0 at 44.1 kHz, as their container says too.

## Delivery profiles

`verify --require-profile` holds the stream to a delivery other than a
disc's primary audio, one or more of three, comma-separated, and files one
finding under the rule of each it does not fit, an error that names every
reason; without the option nothing is said of them. Being an error, the
finding fails the run (exit 7) at the default `--fail-on` and below it, and
`--fail-on fatal` lets the run exit 0 with the finding reported; the same holds
of `--require-disc bd`. A TrueHD stream refuses it.

- `bd-secondary` (`disc.bd_secondary`): the secondary audio stream of Figure
  3-5 of the BDA white paper, Dolby Digital Plus to 256 kbit/s and 5.1, at
  48 kHz. The rate and the channels are read as for `--require-disc bd`.
  Dolby Digital is not in the figure, and is no secondary audio.
- `atsc` (`profile.atsc`): the access unit of A/52:2018 Annex G, 3.3, six
  blocks of every substream the stream carries, beginning with independent
  substream 0 of stream type 0 (G.3.3 has it of the first syncframe of a PES
  payload). A dependent substream is of the independent one it follows, and
  each independent substream numbers its own from 0 (E.2.3.1.2). Where a
  frame has fewer than six blocks, the first access
  unit opens at a frame of independent substream 0 with `convsync` set, and
  each next one where the one before has its six blocks. A/52 asks
  `convsync` of the first syncframe of a PES payload, which can hold more
  than one access unit, and an elementary stream does not show where the
  payloads begin: an access unit that opens without it is no fault here. A
  frame of independent substream 0 that sets it before the six blocks are in
  begins the next access unit there (round 12): the unit it cuts is a fault,
  named with the blocks it has, and after a loss the units are counted again
  from the next frame with `convsync`. That is a reading: Annex G sets the
  flag where a payload, and so an access unit, begins, and E.2.3.1.64 gives
  it to the device that converts the stream to AC-3 to synchronize by;
  neither, nor J.1.4.1, which asks it of the first frame of every CMAF
  sample, says in words that it is clear elsewhere. The
  frames before the first with `convsync` are in no access unit, and the
  access unit the stream ends in is not judged: a stream cut anywhere is
  judged on its whole units, and a stream of fewer than two access units is
  not judged. Annex G is of E-AC-3: AC-3 streams are not checked by this
  profile (their carriage is Annex A). ATSC A/53 Part 6, its constraints on
  E-AC-3, was not checked.
- `cmaf` (`profile.cmaf`): a CMAF track of TS 102 366 V1.4.1 Annex J. Its
  sample is the access unit above (J.1.4.1, F.2), and in frames of fewer
  than six blocks each sample opens with `convsync` set (J.1.4.1). A track
  begins with its first sample, so a syncframe before it (a dependent one,
  or one of independent substream 0 without six blocks or `convsync`) is a
  fault: a stream cut from a track anywhere but a sample is no track. A
  track ends on a whole sample, but a stream that ends inside one is not
  judged, as above. The parameters of each
  substream stay as its first frame has them: `bsid`, `acmod`, `lfeon`, the
  sample rate, `frmsizecod` of AC-3 (F.1, J.1.5.1), `bsmod` where a frame
  carries it and `chanmap`, and so does the number of substreams of a
  sample. `acmod` is never 0; there are independent substream 0 and at most
  dependent substream 0, none of type 2, of one block count (J.1.5.2.1); an
  E-AC-3 stream has `bsid` 16, or an independent substream of 6 or 8 under
  a dependent one (J.1.5.2.2, J.1.5.2.3). J.3 takes 48 kHz and 3024 kbit/s
  at most. `frmsizecod` is read as written: at 44.1 kHz an AC-3 encoder
  alternates its lowest bit, which breaks F.1 as written and is at a rate
  J.3 does not take anyway. ISO/IEC 23000-19, to which J.1.4.1 refers for
  the track format, was not checked; DASH-IF IOP adds nothing to the
  elementary stream.

The 80 AC-3 and E-AC-3 streams of the corpus, read whole (139,272
frames), and the first 60 seconds of 275 E-AC-3 tracks of a library
(512,432 frames) were run with all three. Every stream above 256 kbit/s,
above 5.1 or of Dolby Digital is no secondary audio, and nothing else is:
69 of the corpus and 194 of the library. No access unit of either breaks
A/52 Annex G or Annex F. One library track, three blocks a frame, sets
`convsync` on every sixth frame, at one access unit in three: an ATSC
stream may (a PES payload of three access units), and a CMAF track may not,
so `cmaf` names it and `atsc` does not. Its head, cut where no sample
begins, also has syncframes before the first, which `cmaf` names too; every
other stream and head begins at a sample. Without the option every report
and exit code is what it was, and the rate `--require-disc bd` reads is
too: the sum of F.6.2.2 changes none of the corpus
(`audit/evidence/round-11-2026-12/p5-eac3-profiles.json`).

## The stages held to a second reading of the standard

Most of what the sections above say was found against other decoders, and a
test written by the author of the code it tests repeats the author's reading.
`tools/eac3_reference` is a second reading: a program that works out the
stages of a decode from the text of TS 102 366 V1.4.1 alone, written without
sight of this decoder and frozen before the two were compared. Its first part
has the stages every channel goes through; `hybrid/aht.py` was written a round
later, in the same way, for the adaptive hybrid transform.
`crates/oadec-eac3/src/reference_tests.rs` holds the decoder to both.

**What is verified this way.** The tables of the allocation, the frame
strategies, the sub-bands and default structures and the notch are compared
row by row, and the window with table 6.33. The stages are compared on chosen
cases, which visit a part of the rows of some tables: 249 of the 256 of
`latab`, all 64 of `baptab`, and two of the 32 notches. Of the hybrid transform
the pointer table, the widths, the constants of table E.2.6 and all 956 vectors
of clause E.3 are compared.

| Stage | Clause | Agreement |
|---|---|---|
| Exponents, D15, D25 and D45 | 6.1 | exact |
| Bit allocation, delta segments included | 6.2.2 | exact, pointer by pointer |
| Mantissas and their groups, over two blocks | 6.3 | exact from pointer 6 on; below it within 2^-16 of full scale, since the levels are held to 15 bits |
| Rematrixing, with and without coupling and extension | 6.5, E.2.3.2 | as far as the 15 bits a coefficient is held in allow, bin by bin |
| Standard coupling, with phase flags and the default bands | 6.4, E.1.3.3 | the product rounded down to 15 bits |
| Inverse transform, long and short, and the overlap | 6.9.4, steps 1 to 6 without the saturation | within 1e-12 of the sum of the coefficients, with this decoder's window |
| The window | table 6.33 | within 6e-6, of five decimals printed |
| Spectral extension, with its notch | E.2.6 | within 1e-12 of the sum of what it is made from |
| Hybrid transform: which channels send a bit for it, and in which order | E.1.2.3, E.2.4.2 | exact |
| Its pointers | E.2.4.3 | exact |
| Its gains, codes and vectors, and where a payload lies among the mantissas of the other channels | E.1.2.4, E.2.4.2, E.2.4.4 | exact, every bit position |
| Its mantissas and the transform across the six blocks | E.2.4.4, E.2.4.5 | as far as the 2^-15 a mantissa is cut to, cosines of 13 bits and the 15 bits of a coefficient allow; with those three cuts applied to the reference, and the mirror of a large code below nought, equal |

The dither and the noise of the extension are the decoder's own in these
tests: the standard leaves them open, and the reference takes them as given.

**On real frames** the same stages were compared outside the tests, on 237
frames chosen for the tools they use from 79 files. Some of the files hold the
same stream: by content these are 218 frames, 1 308 blocks, of 74 streams.
Nothing was found but what is listed below. The reference decoded the
exponents, the pointers and the mantissas from the bits. Everything else it was
told, out of this decoder's own parse: the strategies, the parameters of the
allocation, the coordinates, band structures and flags, and the bit positions
where the exponents and the mantissas begin. A field of the syntax misread by
the decoder would then have been misread for both. The order of the stages was
the decoder's as well: that rematrixing comes before the extension rests on
the measurement against Dolby's decoder above, and is not shown by this
comparison.

**Frames with the hybrid transform** were left out of that and compared a round
later: all 25 305 in 13 files, 25 273 by content, of which 15 036 have spectral
extension and 2 493 enhanced coupling. The bits that say which channels have the
transform, the exponents, the pointers, the gains, every code and the end of
every channel and block were read by the reference out of the bits of the frame
and are the same, but for the pointers named below, and of the 49,5 million
coefficients behind the transform the 42,0 million that have bits are those of
the table above, and the others nought on both sides. What the reference was
told is as before. On 51 of the frames, the first, the middle and the last of
each kind in each file, the reference was followed further, through coupling,
rematrixing, extension and the inverse transform to the samples, and nothing but
the precision of the coefficients lies between the two.

In a frame with enhanced coupling that goes as far as the reference does. The
exponents, pointers, gains, codes and the six coefficients of the enhanced
coupling channel itself are compared, and the channels that are not coupled. What
the coupled channels get out of it, and the extension and the samples made from
that, are not: the synthesis is not in the reference.

Two things the first comparison had left open were looked at on the same frames.
The coefficients an extension copies from are those the reference names, for
each of 15,7 million copied. And the low-frequency compensation of an enhanced
coupling channel, below, sets the two allocations apart, and nothing else was
found to: of 14 958 the 12 785 in which none of the bands up to 20 lies 256
above the one before are the same at every step. In the other 2 173 the
excitation differs below band 22, by no more than the compensation that step
sets off, and nothing differs from there on. In 2 072 of them a pointer differs
as well, and the reference read those channels with the decoder's pointers. The
frames written for the tests that have the transform in an enhanced coupling
channel are chosen without that step: what it does to a pointer is held by the
decoder's own tests, not by the reference.

Where the two differ, the difference is one this page describes:

- The line of clause 6.2.2.1 for the SNR offset, read with the precedence of C,
  shifts by the sum of 4 and the fine offset. The reference has that as its
  default and the reading of this decoder, a shift and then a sum, behind a
  keyword, and the keyword is on in the comparison. The clause on the fields
  gives them steps of 3 and 0,1875 dB, which only the second has, and with the
  first no block of the real frames that has a fine offset ends at the bit
  where the next one begins.
- The default coupling band structure is indexed by the number of the sub-band
  here, and by its place in the coupled range in the default of the reference;
  this too was compared with the keyword on. Streams settle it: in 11 980
  frames of four files the two readings give different numbers of bands, and so
  of coordinates to read, and this decoder reads every one of those frames.
- The allocation of an enhanced coupling channel that begins at band 13 has a
  low-frequency compensation the clause does not give it
  ([above](#the-bit-allocation-where-enhanced-coupling-begins-at-its-lowest-sub-band)).
  The tests compare such a channel from band 22 on.
- A mantissa code above its range is read as the highest of the range; the
  standard gives it no value.
- A composite gain of the hybrid transform of 27 to 31 has a first digit the
  standard gives no gain. The length of the codes behind it is then unknown, and
  the decoder refuses the frame; the reference stops there as well. None of the
  25 305 frames has one.
- The lowest code of the hybrid transform's plain quantizer has no value in the
  standard. The decoder gives it what the formula of the others would. It is in
  none of those frames.
- A large code below nought is the mirror of the one above it here, where table
  E.2.6 prints a rounded constant for each side: less than 1,25 units of 2^-15
  apart.
- The dither of a channel with the hybrid transform goes in behind the transform,
  block by block, which the reference has as its second reading, and a coupling
  channel's behind the coupling. Both were measured on Dolby's decoder.
- Left and right of a rematrixed channel with the hybrid transform are rounded by
  the exponents the coefficients come out with, not by those of the stream.
- The clause saturates its output. This decoder hands out what the transform
  gives.
- Exponents come in groups of three, and the last group of a channel can reach
  past its last coefficient. The decoder refuses a frame whose exponents leave
  the range of 0 to 24 there as well, where the reference looks only at the
  ones in use. The standard does not say which. None of 162 147 frames in 80
  files, 75 streams by content, does it.

**What is not**: the reading of a syncframe as a whole, on real frames for the
reason above, and in the tests because their frames come from a writer that
knows the syntax as the decoder does (`tools/eac3_reference/frames.py`). A
field that writer and decoder both take for another would not show. Neither do
the synthesis of enhanced coupling, in either profile, transient pre-noise
processing, and the generators of the dither and the noise. What the coefficients
without bits of a hybrid-transform coupling channel get is measured, not in the
standard, and the reference says only which they are. The sign of a phase flag
has been compared on written frames only: no stream at hand has one set.

## Delta bit allocation, on frames written for it

Delta bit allocation (clause 6.2.2.6) lets an encoder move the masking curve
of a channel by 6 to 24 dB, up or down, over segments of the fifty bands the
bit allocation works in, and so put bits where its own model of hearing wants
them. A block says one of three things of each channel in two bits
(`deltbae`): new segments follow, the state of the block before goes on, or
there is none.

No stream examined does it. The fields are in 221 of 1 345 library tracks,
every one of them AC-3, and each time they say "none"; Dolby's own encoder
writes nothing else
(`audit/evidence/verification-upgrade-2026-11/13-delta-allocation.json`). So
the path stood on unit tests of two functions, and no decoder had been asked
to agree with it. Nor was any fixture an AC-3 stream: nothing in the tests
decoded an AC-3 frame from its sync word to its samples.

`crates/oadec-synth` writes such frames, and not as an encoder would: there is
no transform in it and no model of hearing. A block is told its exponents and
what every mantissa is to be. The bit allocation of clause 6.2.2 is worked out
a second time, the delta included, from tables the tests hold equal to the
decoder's, and each mantissa is quantised to the quantiser its pointer names.
What a decoder has to make of a frame is then known twice. Exactly, as
exponents, pointers and transform coefficients, which the tests compare with
what the frame parser read. And as samples, to the accuracy of floating
point, through the inverse transform of clause 6.9.4 written from its
definition: a sum of 256 cosines for each sample, windowed and overlapped.
The part of the syntax written is narrow: `bsid` 8, two channels, no
coupling, no rematrixing, long blocks, exponents sent one by one (D15) or
reused, no dither.

The mantissas are what makes such a frame a test. The width of a mantissa
follows from the bit allocation, so a decoder that moved the curve otherwise
than the writer did reads other bits from the first pointer that differs, and
has lost the rest of the block.

### The references

Eight streams, whose names begin `ac3-` (`oadec-synth list`):

| Stream | What it carries |
|---|---|
| `ac3-plain` | no delta; every quantiser from no bits to sixteen |
| `ac3-delta` | every state a block can leave a channel in: new segments, the same again, none, a block that says nothing, on two channels out of step |
| `ac3-delta-codes` | each of the eight codes of a segment, from 24 dB down to 24 dB up |
| `ac3-delta-no-length` | segments of no length: every field of the tool, and no band moved |
| `ac3-delta-eight-segments` | eight segments a channel, the most a block sends, the last ending at the fiftieth band and one beginning at an offset of 31, over channels of the widest bandwidth |
| `ac3-delta-silent-first-block` | a frame whose first block says nothing, after a frame that ended with a delta in force: there is none (clause 4.4.3.47) |
| `ac3-delta-44100`, `ac3-delta-32000` | the states again at the other two sampling rates, where the hearing threshold under the curve and the size of a frame are others |

FFmpeg's decoder and Dolby's give the samples of every one, and so does this
decoder. That is the first time an applied delta has been compared with
anything. Dolby's is the `dlbac3dec` element of the Dolby Reference Player,
run as a program on a file; a second front end to the same engine is within
165 dB of the element on every stream the element decodes.
`tools/synth_accept.py` records what the two
decoders made of each stream in `crates/oadec-synth/specs/ac3.tsv`, and the
tests hold the streams to the record.

Agreement is a signal-to-noise ratio here, since nothing about AC-3 is
lossless, and the tool asks for 80 dB on every channel. That is far from both
sides. A decoder that took one mantissa at another width is under 20 dB, and
at about 0 dB when it happens in every frame. One that read every mantissa is
as near as its arithmetic: this decoder at 152 dB of the writer's samples,
which is what 32-bit float leaves (written to a file, its samples are the
writer's bit for bit), FFmpeg's at 138 to 139 dB, and Dolby's between 103 and
138 dB.

The spread of Dolby's has one cause, and rounding found it. Its decoder holds
the levels of the five symmetric quantisers, the thirds, fifths, sevenths,
elevenths and fifteenths of tables 6.19 to 6.23, to fifteen fractional bits.
Against the writer's samples with those levels rounded so, it is at 138,5 to
138,9 dB on every channel of every reference; against the fractions it is
nearest where the fewest mantissas are that coarse, and by the arithmetic a
stream with no others would leave it at 96 dB. This decoder kept the
fractions when this was measured, as FFmpeg's does. It has since taken the
levels to the nearest `2^-15` too (*The precision of a coefficient*, above).

### The questions

Seven more streams, `probe-ac3-…`, are frames the standard forbids, or leaves
to be read two ways, or frames nobody can read. What each decoder made of
them:

| The frame | FFmpeg's decoder | Dolby's decoder | This decoder |
|---|---|---|---|
| The delta is laid out in the mantissas and the fields say "none" | other samples | decodes no frame | decodes no frame |
| "Reuse" after "none" in one frame | applies the segments sent before the "none" | "none" goes on | "none" goes on |
| "Reuse" in the first block of a frame | applies the segments of the frame before | does not decode the frame | applies nothing |
| The reserved code of `deltbae` | gives the frame up | goes on with no delta | goes on with no delta |
| A segment that runs past the fiftieth band | gives the frame up | does not decode the frame | applies the part within the bands |

The first is the control: nobody can read mantissas laid out for a curve the
frame keeps to itself, and nobody does.

*"Reuse" after "none".* The pseudo code of clause 6.2.2.6 applies the stored
segments whenever the code is 0 or 1, and FFmpeg's decoder does as it says.
Table 4.11 calls code 0 "reuse previous state", and the state before is
"none": Dolby's decoder reads it so. It gives the samples of the frames laid
out with the delta off (`probe-ac3-reuse-after-none-kept`) and decodes none
of the frames laid out with it on. This decoder read the sequence as the
pseudo code has it until the frames had been put to Dolby's. It keeps the
state now: for each channel it holds whether a delta is in force, apart from
the code the block sent, and a "reuse" leaves that as it was. It gives the
samples Dolby's decoder gives and refuses the frames Dolby's refuses. No
stream examined has the sequence, none of them applying a delta at all, and
over the corpus the binary before and the binary after write the same bytes
(`audit/evidence/engine-round-2026-11/18-reuse-keeps-none.json`).

*"Reuse" in a first block.* Clause 4.4.3.49 forbids it and so does not say
what it would mean. Three decoders, three readings. The probe has two
layouts, one for FFmpeg's reading and one for this decoder's
(`…-first-block-empty`), and their mantissas differ. Dolby's decoder writes
the same bytes for both: it turns such a frame away before it comes to the
mantissas.

*The reserved code.* Clause 4.4.3.48 says of the coupling channel's field,
whose table the channels' field shares, that a decoder should not decode
audio and should mute. FFmpeg's decoder does that. Dolby's does not, and
neither does this one.

*A segment past the last band.* The pseudo code has no bound and would write
past its array. The two outside decoders agree that such a frame is not to be
decoded.

`verify` had no rule for the last three when this was written. It warns of each
since: `audblk.parameter_reuse`, `audblk.delta_reserved` and
`audblk.delta_range`. A warning leaves the exit code of `verify` and of `decode`
at 0, unless `verify --fail-on warning` or `--fail-on info` asks for 7.

### What it gave the tests

Eighteen mutations of the AC-3 path went into `tools/mutants.py`: eleven of
the delta (its codes, where a segment begins and ends, whose segments are
whose, what a block that says nothing leaves in force) and seven of the rest
of an AC-3 frame (the span of `crc1`, the fields of a block, the dither flag,
the hearing threshold and the frame size at the other sampling rates).
Fifteen of them survived the tests as they were. None survives now, and
the tests over the written streams catch all eighteen by themselves.

Not written: the delta of the coupling channel (`cpldeltbae`), which needs
coupling; E-AC-3 frames, which switch the fields on with `dbaflde`; more than
two channels, an LFE, grouped exponents (D25 and D45), short blocks and
rematrixing. Measured:
`audit/evidence/engine-round-2026-11/16-synthetic-ac3-delta.json`.

## What a stream says of its downmix

A stream of more than two channels can say how it would be mixed down to two:
which downmix its maker prefers, Lt/Rt or Lo/Ro, and for each of the two the
level of the centre channel and the level of the surround channels. AC-3 has
the five fields in the first extra word of its alternate syntax (TS 102 366
clauses D.1.2 and D.1.3, `bsid` 6), E-AC-3 in its mixing metadata (clause
E.1.2.2), where a mode without a centre or without a surround channel leaves
the level of that channel out. Nothing in a decode to the channels of the
stream depends on them, oadec makes no downmix, and until now it read past
them. They are what a second encode of a decode has to be told, so `info` and
`verify` report them: a `Downmix:` line, and `downmix` in the JSON, a list
with an entry for each thing the frames of the first programme say and the
number of frames that say it. A decode prints the line too, with the rest of
what it says of the stream it read.

```text
Downmix:           Lt/Rt preferred, Lt/Rt centre -4.5 dB surround -1.5 dB, Lo/Ro centre -1.5 dB surround -6.0 dB x282
```

An entry has `preferred` ("Lt/Rt", "Lo/Ro", "not indicated" or "reserved",
table D.1.1), the four levels in dB as tables D.1.2 to D.1.5 have them
(`ltrt_centre_db`, `ltrt_surround_db`, `loro_centre_db`, `loro_surround_db`;
strings, since one of the levels is "-inf"), and `codes`, the fields as they
stand in the stream. A level is null where the stream does not say it, and
where it says one of the three surround codes the tables reserve, which
`codes` then shows. The alternate syntax of AC-3 carries all five fields
whatever the mode, and the notes of the tables reserve the meaning of a field
for a mode without the channels it speaks of: such a field is not reported.
A stream none of whose frames says any of it has an empty list, and `none
said` in its line.

The reading is held to what an encoder was told. Dolby's encoders take the
five as options, so a stream they write is one whose fields are known without
reading it. Eight settings have every value of every option among them, the
Lt/Rt and the Lo/Ro value of a channel never the same, and each went through
three encoders: E-AC-3 with JOC from a master, E-AC-3 and AC-3 from a file of
5.1. 22 streams came of it, the AC-3 ones in the alternate syntax, and every
one says, in every frame, the levels its encoder was told and the downmix it
was told to prefer. Three things beside that. Told `ltrt-pl2`, the two E-AC-3
encoders write the code that table D.1.1 reserves, 3, which is reported as
reserved with its number. The AC-3 encoder refuses that option. And an encode
of two channels says nothing in either syntax, though the AC-3 one carries
the word. Measured:
`audit/evidence/engine-round-2026-11/58-what-a-stream-says-of-its-downmix.json`.

A track need not say one thing for its length, and the number of frames
beside an entry is there to be read. Of the 1 088 tracks of AC-3 and E-AC-3
of one shelf, read whole, 727 say nothing of a downmix and 359 say one thing
in every frame. One says its downmix in 96 657 of 217 123 frames, the others
being frames of the plain syntax, in 31 runs. One says a second downmix,
every code zero, in 2 530 of its 285 382 frames, four stretches of 16 to 24
seconds. And one says a second dialogue normalisation, -31 for -27, in four
frames of its last three seconds. Each is an encoding joined of pieces, and
none of the three showed in the first minute of its track
(`audit/evidence/engine-round-2026-11/62-a-library-read-from-end-to-end.json`).

## What a metadata container declares, and the JOC sequence counter

An EMDF container says three things of itself, around its payloads: the
version of its syntax (TS 102 366 clause H.2.2.2.2: 0 for the syntax of the
annex), a key identifier (H.2.2.2.3: which key its protection words were
computed with, the values "implementation dependent"), and the lengths of
its two protection words (H.2.2.4.1 and H.2.2.4.2, where 00 for the primary
length is reserved). The words are keyed and their computation is not public
(H.2.2.4.3), so oadec does not check them, and nothing described here reads
one. What a container *declares* is public syntax, and it is counted:
`verify --json` has it as `emdf.protection` (`containers`, `key_ids`,
`versions`, `primary_bytes`, `secondary_bytes`, `reserved_primary_code`, and
`changes`, the containers that declare another key identifier or another
length of a word than the container before them), the report in words has a
`Protection:` line where the stream has a container, and three rules file
what stands out, at its frame:

| Rule | Fires on |
|---|---|
| `emdf.syntax_version` | a container whose version is not 0 |
| `emdf.protection_reserved` | a container whose primary length is coded 00 |
| `emdf.protection_changed` | a container that declares another key identifier, or another length of a word, than the container before it |

The other thing a stream says of where it comes from is the sequence counter
of its JOC payloads. TS 103 420 clause 6.3.3.3: it goes up by one with every
frame, to 1 023, and starts again at 1; 0 is the first frame of a bitstream,
or the first after a splice. The object decode has followed it for as long
as it has reset the matrices at a splice. `verify` follows it too, and files:

| Rule | Fires on |
|---|---|
| `joc.sequence_restart` | a payload after the first whose counter is 0 |
| `joc.sequence_gap` | a payload whose counter is neither 0 nor the one after the counter of the payload before it |

`verify --json` has `seq_count_first`, `seq_count_restarts` and
`seq_count_gaps` in its `joc` object, beside `seq_count_zero`. The line the
object decode prints (`splices: … restarted the sequence counter, … did not
follow the previous one`) counts the same two things, and a test holds the
two to each other on a stream put behind itself and on one with a frame
taken out. A frame that is there without a payload that is used had its number,
and leaves no gap; where the objects end, the count begins anew.

All five are at `info`. They fail nothing but a `verify --fail-on info`, and
a decode keeps its verdict. What each is worth is a question for a count of
streams, which is what `info` is for until one has been made:

- **The corpus**, 76 streams of the family, 46 of them with containers
  (79 598 containers). Every stream declares one thing from its first
  container to its last: key identifier 0 in 25 streams and 1 in 21, a
  primary word of four bytes and a secondary of one, version 0. Of the 24
  streams with JOC, 23 begin with a counter of 0 and one with 11, a track
  that does not begin where its encoder began; none has a gap.
- **A library**, the first minute of each of 1 260 tracks (755 AC-3 and 505
  E-AC-3, of 347 titles), 370 of them with containers (688 011 containers).
  The same: key identifier 1 on 226 tracks and 0 on 144, four bytes and one,
  version 0; no track names two keys, and not one container declares anything
  else than the container before it. Of 128 tracks with JOC the counter
  starts again in three, and in none of them at a splice: each holds the
  counter at 0 over its first frames (31, 47 and 375 of them, the longest
  twelve seconds) and counts on from there. The head of the third is kept in
  the corpus, where it is the one stream on which a rule of the five fires.
  No counter fails to follow.

So three of the five have never fired on a real stream, and would mark one
whose containers changed hands; `joc.sequence_restart` fires on streams that
are sound, where every frame of a lead-in says it is the first; and
`joc.sequence_gap` has yet to be seen outside a stream with a frame taken
out. A minute is the head of a track: what a whole one does at a seamless
branch or a change of reel is not in this count, and is why none of the five
is more than information yet.

Measured: `audit/evidence/engine-round-2026-11/31-ac3-census-rules.json`.

### What is missing from the stream

The counter says more than that it does not follow on: it says how many frame
groups are not there. The reports name the place and the length, in the
fields of the [TrueHD section](truehd.md#what-is-missing-from-the-stream):
the text of a decode and of `verify` in a `missing:` line, `verify --json` in
`missing` and `missing_count`, and the JSON report of a decode in the same
fields of [`delivery.length`](exit-codes.md#the-state-of-a-delivery), with
`joc_sequence_counter` as the `basis`. The reports of `emdf` and `oamd` do not
have them. `verify` gives the sample a decode of
the core would write at. No sample, verdict or exit code changes with it.

A length is given where everything it rests on is seen: the two groups the
counter does not follow on between touch, byte to byte; each has one JOC
payload, in a carrier whose checksum holds; both are as long; and the counter
skips no more than half a turn, 511 groups. That is what a stream has where
groups were cut out of it. In every other case the place is told and the length
is not known (`null`):

- Other bytes lie between the two groups, those of another programme among
  them. `verify`, and a decode under
  `--on-crc-error decode`, hold a syncframe to the sync word after it and skip
  a sound one right before bytes of no frame, so that a group among those
  bytes may not be missing at all.
- A group without a payload that is used, one whose carrier does not decode, or
  a concealed one, lies between
  them. It is there and is counted, and nothing says what its counter was.
- A group has two payloads, whether both read or not, so that a step of the
  counter is no group.
- The counter moves on by more than half a turn, which is as well a step back:
  a group that came twice, or a stream laid behind a part of itself.

A length is the shortest the counter allows, modulo 1 023 groups: a cut may be
any number of turns longer. Groups that changed places are told as places of
their own, though none is missing. A counter of 0 begins another stream, so
what is missing before it is not told, and neither is what is missing at the
end. In a stream without JOC nothing counts the frames: skipped bytes are told
as a place of unknown length (`skipped_bytes`). At a change of the sampling
frequency another stream begins, with a counter of its own; a decode that ends
there tells nothing of what is behind it.

The groups after the place follow the ones before it, and their object
metadata stays on their samples. `decode --fill-missing` puts silence there
where the counters beside the place bear the length out, and nowhere in a
stream without JOC or where frames of another programme lie between the groups
([`truehd.md`](truehd.md#filling-what-is-missing)).

### The same container in a TrueHD access unit

The Evolution frame of a TrueHD access unit is this container without the
sync word and the length a skip field puts before it, and it says the same
three things of itself. `verify` has them as `extra.protection` and files
three rules at the access unit: `evo.syntax_version` and
`evo.protection_changed`, at `info` like the two of this family they mirror,
and `evo.protection_reserved`, which is older and a warning. A test makes
each of the three from the fixture, by changing the bits of one frame that
say it and putting the parity of the extra data right; a frame with no
primary word and a secondary word of eight bits is as long as the frame it
was made from, so the reserved code can be shown with nothing else of the
frame moved.

The count is shorter than the one above, because there is one answer in it.
In the corpus, 41 of 55 streams carry Evolution frames, 227 395 of them; in
a library, the first minute of 137 of 157 TrueHD tracks does, 256 309
frames. Every frame of every one names key identifier 0, a primary word of
one byte and no secondary word, at version 0, and none declares anything
else than the frame before it. The key identifier 1 that half of the E-AC-3
streams name is in no TrueHD stream. So none of the three rules has fired on
a real stream; each would mark one whose frames changed hands.

Measured: `audit/evidence/engine-round-2026-11/33-what-an-evolution-frame-declares.json`.

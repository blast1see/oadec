# E-AC-3 format notes

Facts about AC-3 / Enhanced AC-3 (ETSI TS 102 366 V1.4.1) that the decoder
relies on and that took a measurement or a second reading to pin down.
Clause numbers refer to that document unless another is named; "measured"
means checked on the streams listed under `docs/evidence/`.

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
  - **A coupling channel coded with the hybrid transform** gets no dither
    for its coefficients without bits (`hebap` 0) by default: annex E gives
    them no value, and the transform across the blocks has nothing to give
    them. What Dolby's decoder gives them has since been read, and is drawn
    when it is asked for (below).
  - **Frames of fewer than six blocks** and **a substream converted from
    AC-3** are in no stream at hand. The first take the states of the blocks
    they have; the second is taken as the independent substream it is.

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
  every coupled coefficient. Neither was put to Dolby's decoder.

  `Decoder::set_aht_coupling_fill(AhtCouplingFill::Dolby)` (and
  `ProgramConfig::aht_coupling_fill`) draws it, in standard coupling only;
  on the command line, `decode --aht-coupling-fill dolby`, which says so on
  stderr once the command line is accepted and the stream has opened. It is
  off by default: the default decode leaves the coefficients at zero, as the
  standard has them, and with the dither off (`--no-dither`) a decode is the
  same to the bit whatever is chosen. It is not refused where it has nothing
  to act on, a TrueHD stream or a decode without dither: it says there, in
  one line on stderr, that it changes nothing.
  `tools/aht_cpl_fill.py` states the rule again in Python, checks it against
  values read off Dolby's decodes, and sets a decode with the fill and one
  without against a reference decode.

  What the fill gains, and why it is not the default (round 8, rows M9.8
  and M9.8b, whose thresholds were written down before they were run). On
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
  thresholds were not loosened: the fill stays an option, and the default
  decode leaves those coefficients at zero
  (`docs/audit/evidence/round-8-2026-12/m9-coupling.json`).

  Before this the decoder drew an even spread within 0,5 from a generator of
  its own. The scale had been measured, as a power ratio of 2,00 to a spread
  within 0,707, and read as "Dolby scales by 0,5". The power was right and
  the reading was not: a triangle within 0,707 has the power of an even
  spread within 0,5.
- **Decorrelation of the coupled channels, which Dolby's decoders do to an
  E-AC-3 stream and this decoder does not.** Above the coupling begin
  frequency the channels of a stream are the coupling channel times a
  coordinate for each (clause 7.4), and that is all this decoder makes of
  them, as FFmpeg's does. Dolby's decoders make more of them when the stream
  is E-AC-3, and nothing more when it is AC-3. For a coupled coefficient `X`
  of the plain decode they write

      a X + b D(X),    a^2 + b^2 = 1

  where `D` is a filter along the blocks, on the same coefficient in the
  blocks before: a delay of one block and an all-pass of three poles,
  `z^-1 (c3 + c2 z^-1 + c1 z^-2 + z^-3) / (1 + c1 z^-1 + c2 z^-2 + c3 z^-3)`
  with `c = (-0,0944, 0,0242, -0,3957)`, which is a real pole at 0,7555 and
  a pair at radius 0,7237 and 117,18 degrees either way. `X` is the
  coefficient as the plain decode has it, with its coordinate on it and its
  dither in it. The pair `(a, b)` is another for every block and for every
  coupling sub-band of twelve coefficients, and of the two channels of a
  stereo stream the second takes `b` with the other sign. It is a
  decorrelation: the level and the spectrum of a channel stay, and the two
  channels are no longer one waveform.

  How it was found. With the dither of both decoders the same, one source
  encoded by FFmpeg as AC-3 and as E-AC-3 stood at 79 to 92 dB against
  Dolby's decode in the coupled region as AC-3 and at 7 to 9 as E-AC-3.
  Fifteen test signals, one thing apart from the next
  (`tools/coupling_mix.py signals`), encoded both ways at 128 kbit/s, say
  what sets it off. A band of noise the two channels share above 5 kHz over
  a tone of 440 Hz, at levels that stay, move slowly or fast, come in bursts
  or with other noise in each channel, or twelve sines in its place: 92 to
  114 dB in the coupled region, as E-AC-3 and as AC-3. The same with noise
  of each channel's own between 1 and 4,5 kHz, under the coupling begin
  frequency: 0,1 to 6,3 dB as E-AC-3 and 89 to 106 as AC-3. With that noise
  30 dB lower: 90 dB again. With it in the left channel only: 5,7 dB in the
  left and 90,5 in the right. What a channel has of its own under the
  coupled region decides what is done to it in the coupled region. One of
  the first kind, whose levels jump every 100 ms, stands at 54 dB in one
  channel: one block of 2 063 holds all of the difference, a block a jump
  falls in.

  What it is. `tools/coupling_mix.py mix` fits the filter on the
  coefficients of the two decodes, and then the pair of every block and
  sub-band. On four of the test streams the fitted taps are the all-pass
  above to 0,00002, the same in every sub-band and in both channels, and
  with the pairs the model gives Dolby's coefficients to 89 to 95 dB. On
  music, whose coordinates move from block to block, it gives them to 81 dB
  with the all-pass fitted on the music and to 89,5 with the one above; with
  the filter put before the coordinate, to 32. `a^2 + b^2` is 1,0000 at the
  median. `a` falls with the sub-band (0,93 in the first to 0,81 in the
  eighth where only the left channel has noise of its own), spreads by 0,02
  to 0,10 from block to block, and is 1 in every block for a channel that
  has none. The same left channel stands at 0,72 to 0,61 when the right
  channel has other noise of its own: the pair of a channel depends on the
  other channel too.

  Both of Dolby's decoders here do it, and do the same: the decode filter of
  the Dolby Encoding Engine and the element of the Reference Player stand at
  110 to 129 dB from each other in the coupled region of four streams, which
  is the 24 bits of the first, and at 0,8 to 8,4 dB from this decoder in the
  channels that are decorrelated.

  More than two channels. On a 5.1 stream of Dolby's encoder the left and
  the right take the filter with opposite signs, the left the plus, the
  centre takes none, and the surround pair takes it with opposite signs
  again, the other way round: the left surround the minus and the right
  surround the plus (with one mix for all blocks, the filtered weights are
  +0,50 left, -0,46 right, -0,59 left surround, +0,45 right surround). The
  5.1 streams measured since give the surrounds the same signs in all but a
  few hundredths of a percent of their blocks. On a 7.1 stream of a library
  the left and the right take it with opposite signs too, the left the plus
  (+0,88 and -0,84), and the four surround channels take another all-pass of
  the same kind,
  `c = (0,3628, 0,2547, 0,4212)`: a real pole at -0,7588 and a pair at
  radius 0,7451 and 74,59 degrees. Both streams code the coupling channel
  with the hybrid transform, whose coefficients without bits this decoder
  then left without the value Dolby's gives them (above), so the pairs of
  single blocks could not be read on them, and which channel takes which
  filter was not worked out.

  The objects are not touched by it. A JOC stream whose core uses coupling
  (`pi-head-joc384.ec3`), decoded by Dolby's decoder to channels, stands at
  -0,9 to 4,5 dB from this decoder's in the coupled region of the left, the
  right and the surrounds, and at 43 and 23 dB in two bands of the centre,
  which is not decorrelated. Decoded to objects, its eleven objects stand at
  42 to 48 and at 17 to 25 dB in the same two bands, where the centre
  stands: the objects are made of the plain core.

  What is not known is the rule for `a`. Dolby's patents US 9,489,956 and
  US 9,830,916 describe a decoder that does this to the coupled channels of
  an AC-3 or E-AC-3 stream: an all-pass along the blocks after a fixed
  delay, the second channel with the other sign, and a weight estimated,
  block by block, from how alike each channel is to the sum of the channels
  in the bands under the coupling begin frequency, lowered with frequency,
  with noise added to it. What was measured here has that shape, and the
  weight moves from block to block as a weight with noise in it would. It
  was not read, and nothing of Dolby's decoders was opened; so this decoder
  leaves the coupled region as the standard has it. A decode here and
  Dolby's then differ, in the coupled region of an E-AC-3 stream whose
  channels have wideband content of their own, by as much as two
  decorrelated copies of one signal do: 0 to 9 dB.
  `docs/audit/evidence/engine-round-2026-11/52-what-dolbys-decoders-do-to-coupled-channels.json` is the record.

  An experimental mode does it (`oadec_eac3::decorr`,
  `Decoder::set_decorrelation`), off by default. It is not Dolby's
  decorrelation, and a decode with it is not claimed to equal Dolby's: the
  filter and the signs are taken as measured above, and the weight `a` is
  this decoder's own estimate, fitted on Dolby's decodes of test signals,
  with no randomness in it.

  On the command line `decode --decorrelate` turns it on, for a decode to
  samples (`--format wav` or `pcm`, to a file or to standard output). The
  option is experimental and off by default. Its weight is this decoder's
  estimate fitted on measurements, and a decode with it is not claimed to
  equal Dolby's. An object output and a TrueHD stream refuse it (exit 2):
  the objects of a JOC stream are made of the core as the standard has it,
  with the option or without. The example
  `cargo run --release -p oadec-eac3 --example decorrelate -- in.ec3 out.wav experimental core-only`
  decodes the independent substream with the scope given by hand; of the
  two fixtures whose programme is that substream alone it writes, bit for
  bit, what `decode --decorrelate` writes.

  Where it runs: an E-AC-3 independent substream that the caller says is
  the whole programme (`ProgrammeScope::CoreOnly`), in 2/0 without the LFE
  or 3/2 with or without it, in a block with standard coupling whose
  coupling channel is not coded with the hybrid transform. The left and the
  right take `b` with opposite signs, the left the plus; the surround pair
  too, the left surround the minus and the right surround the plus; and the
  centre and the LFE are left alone. Before round 8 the surround pair took
  the two signs the other way round. With them as they are, on the four
  5.1 streams named before the check was run (row M9.9, passed;
  `docs/audit/evidence/round-8-2026-12/m9-coupling.json`), each of
  the eight surround channels came 7,14 to 21,25 dB closer to Dolby's
  decode; on the corpus the option changes nothing but Ls and Rs of a 5.1
  stream, and a decode without it is the same to the byte on all 127
  streams. AC-3, a dependent substream, a programme that
  has one (which channel of a 7.1 programme takes which filter was not
  worked out), a substream converted from AC-3, 2/0 with the LFE, enhanced
  coupling, a coupling channel coded with the hybrid transform and a
  concealed frame are left as the standard has them, and
  `Decoder::decorrelation_status` says why.

  The scope comes from the programme (`ProgramConfig::decorrelation`). A
  decoder sees only its own substream, and a dependent substream comes
  after the independent frame of its group, so with the mode on each
  independent frame of the programme waits for the frame after it, or for
  the end of the stream, before it is decoded: a dependent frame there says
  the programme has dependent substreams (`WithDependents`), anything else
  says it is the independent substream alone (`CoreOnly`). A change of
  scope in mid-stream, a dependent substream that comes or goes, sets the
  filters to rest, and a decoder made anew for a substream that comes back
  is told the mode as the first was. `--core-only` takes its scope from the
  programme too, not from what it writes: the 5.1 core of a 7.1 programme
  is left as it is. Every group, sample and count is what it is with the
  mode off, but for the samples the decorrelation changes; each group comes
  one frame later, and what a waiting frame counts is filed where the frame
  is. With the mode off nothing waits. The summary of a decode and its
  JSON report (`decorrelation`) say, for the programme, the outcome of
  every frame of its substreams: applied, or not and why
  (`decorrelation not applied: AC-3 stream`, `... unproven mapping
  (programme has dependent substreams)`, `... concealed frame`, and the
  others above), and how many frames each.

  What Dolby's decoder was measured to do with the weight. Thirty-four
  stereo test signals (`tools/coupling_mix.py signals`), each encoded by
  FFmpeg to E-AC-3 at 128 kbit/s, and the stereo fixture
  `eac3-20-coupled.ec3`, all coupling from bin 49 in eight sub-bands, were
  decoded by the Reference Player's decoder and by this one, and `a` was
  read for every block, sub-band and channel with the all-pass above
  (`a^2 + b^2` is 1,0000 at the median on every signal):

  - `a^2` falls with the sub-band by the same factor on every signal, to
    0,754 of the first in the eighth, wherever a channel is decorrelated;
    and `a` is 1 in every sub-band where it is not.
  - What decides whether a channel is decorrelated is whether it has
    content between about 1 kHz and the coupling begin frequency, and how
    much. A tone of 440 Hz there does nothing; a tone of 2 kHz does as
    much as noise. With that content 20 dB or less under the channel's
    power the channel is turned, and as far at 20 dB down as at 0; at
    27 dB or more down it is not.
  - How far it is turned depends on the other channel of the pair, and only
    on how unlike the two are there: the left channel takes the same
    `a` (0,87 in `a^2`) whether the right channel has the same noise or
    nothing at all, 0,80 with noise at 30 degrees from its own, 0,68 at 60
    degrees, 0,52 with other noise. Neither the level of the coupled region
    (the coordinates; three signals 12 dB apart agree to 0,01) nor the level
    of the content counts.
  - `a` moves smoothly from block to block, its correlation from one block
    to the next 0,6 to 0,9, gone after 12 to 24 blocks: it is made from the
    signal, not drawn.
  - The second channel of the pair is turned some 0,1 radian more than the
    first on most of the signals, two channels with the same input
    included, and the other way round on two.

  The share `rho` of the rule before (the part of a channel's own region
  that the other channels have too, from bin 2) predicts none of this: it
  is 1 for the left channel where the right has the same noise and 0 where
  the right has none, and Dolby turns the channel alike in the two; and on
  the stereo fixture the shared 440 Hz tone holds it near 1, so that the
  mode moved the coherence of the pair by 0,008 to 0,023 where Dolby's
  decode stands 0,75 to 0,95 below the plain one.

  The weight, per block, per channel and per coupling sub-band, every
  constant fitted on 24 of the test signals and none of it Dolby's rule:

  1. Powers smoothed along the blocks by 1/8: of the whole channel, of each
     band of twelve bins counted down from the first coupled bin to bin 13,
     and, of a pair, the product of the two channels in each such band.
  2. The activity `w` of a channel: the power of those bands over the whole,
     0 at -27 dB and under, 1 at -17 dB and over, a line in dB between.
  3. The coherence of a pair: in the highest band in which each channel
     has more than -27 dB of its power, the magnitude of the product over
     the root of the powers; 0 where both channels have content there but
     in no band in common.
  4. The angle `t = w 0,42 (1 + w' (1 - coherence)^0,68)`, `w'` the
     activity of the other channel of the pair.
  5. `a = cos t h^(w/2)` and `b = sqrt(1 - a^2)`, with
     `h = exp(-0,00336 (f - 54,5))` for the centre bin `f` of the sub-band,
     and 1 under bin 54,5.

  Fitted per block, the angle misses Dolby's by 0,056 radian (root mean
  square). The bin 13 is only known to lie between bin 5 and bin 13; the
  ramp of the activity and the smoothing are fitted loosely (with smoothing
  by 1/4 or 1/16 the miss is 0,0569 and 0,0560); `h` was measured on one
  coupling range only. The rule turns the two channels of a pair alike,
  which leaves their coherence, a function of the sum of the two angles, as
  measured, and not the split.

  The filter state is zero at the start, after a reset, a change of layout,
  mode or scope, and across a concealed frame. A bin that is not coupled in
  a block starts again from zero; when the coupling range changes, the bins
  that stay keep their past, and the smoothed powers start again. The first
  block of a run of coupled blocks of a bin comes out as the plain decode
  and only fills the filter, which is this decoder's choice: `a X` alone
  would take the level of that block down by `a^2`. A state value under
  1e-30 is taken as zero, so that silence does not run the recursion
  through subnormal numbers.

  How it stands against Dolby's decode, by `tools/coupling_mix.py measure`
  with the coherence of the pair in each sub-band, whose target is to stand
  within 0,10 of Dolby's:

  - On the 24 signals the constants were fitted on, within 0,032 in every
    sub-band, where the plain decode stands up to 0,94 away.
  - On the signals held out of the fit: the stereo fixture 0,034 (the plain
    decode 0,97), `both-phi60` 0,046, `wide-both` 0,072, `tone2k` 0,076,
    `tone2k-left` 0,004, `chord-both` 0,100. Over the target: `mid-both`
    0,106 and `noise-tone` 0,184. There Dolby turns two channels that have
    nothing in common by 1,72 and 1,82 radian between the two, where the
    rule stops at 1,68; over the signals of that kind Dolby's sum runs from
    1,61 to 1,92, and nothing the rule reads was found to tell them apart.
  - `tone2k3k` showed that the coherence fell back to 1 for two channels
    with content in no band in common; it is not held out since, and stands
    at 0,248 for the same reason as `noise-tone`.
  - Not followed: `low-only` (nothing in the coupled region but what the
    encoder leaves there), 0,479, and `same-eqcpl` (the two channels the
    same), 0,159.
  - The power of a sub-band stands within 0,21 dB of Dolby's on every
    signal but `low-only` (3,3 dB), the spectral figure within 0,26 dB but
    on the signals of tones (0,34 to 4,1 dB), the step at the block
    boundaries within 0,13 dB of Dolby's, and the phase of the pair within 3
    degrees of Dolby's wherever Dolby's coherence is 0,15 or more.
  - The authored scene says little: its coupled region is close to silence
    but for one transient in its second to last block, which Dolby's decode
    has 2,9 to 4,7 dB lower than this decoder's in every channel, whether
    decorrelated or not. The coherence of its two pairs stands within 0,057
    of Dolby's.

  What the mode does not claim:

  - That it equals Dolby's decode, or that its weight is Dolby's rule.
  - That it follows Dolby where the measurements above did not reach:
    other coupling ranges, 5.1 (the surround pair is treated as the left
    and the right are, which was not measured), music.
  - That a channel keeps its power after a coupled transient where the
    stream ends: what `D` still holds then is lost. On the authored scene,
    whose coupled region is silence but for one transient in its second to
    last block, the surrounds lose 2,0 to 2,6 dB there by sub-band; its left
    and right have nothing from bin 13 up and are left as they are.
  - That the first block of a run of coupled blocks is decorrelated: it is
    the plain decode, by this decoder's choice.

  Measured afterwards on streams that were not made for the fit, the mode
  does not hold, and on one of them it is further from Dolby's decode than
  the plain decode is:

  - Of 56 E-AC-3 streams of commercial releases, five use coupling. The mode
    runs on every frame of one of them: stereo, 224 kbit/s, coupled from
    coefficient 169 in four sub-bands, no AHT. Dolby's decode of it is
    close to the plain decode: the coherence of the pair in the plain decode
    stands 0,25, 0,01, 0,00 and 0,00 above Dolby's by sub-band. With the
    mode on it stands 0,41, 0,79, 0,03 and 0,00 under Dolby's: the mode
    decorrelates where Dolby's decoder all but does not. The pre-echo
    figure of `measure` goes from 0,1 and 0,8 dB over Dolby's in the two
    channels to 5,0 and 5,2 dB.
  - On a 3/2 stream with the LFE, coupled from coefficient 73 in three
    sub-bands, three frames in four have a coupling channel coded with AHT
    and are left as they are. The coherence of the two pairs stands 0,43 to
    0,74 above Dolby's in the plain decode and 0,36 to 0,48 above with the
    mode on. Dolby's decoder decorrelates the frames with AHT too, then;
    this mode does not.
  - Two of the five have AHT in nearly every frame, and one is a programme
    with a dependent substream: the mode leaves them as the plain decode.

  So the fit stands for the streams it was made on (FFmpeg's, 128 kbit/s,
  coupled from coefficient 49 in eight sub-bands) and not beyond them. Until
  it is fitted again on other coupling ranges and on programme material, a
  decode without the option is the closer one to Dolby's on a stream like
  the first above.

  `tools/coupling_mix.py measure` sets a decode with the mode on against
  another decode of the same stream, a reference decoder's among them, by
  channel and sub-band.
- **Decoder delay.** The first 256 output samples are the first block's
  half window over silence. The Dolby decoder drops them; FFmpeg and oadec
  keep them. Object metadata counts time from the first frame's first
  sample, so the object output drops them too.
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
  `pi-head-spx192.ec3`, opened after the rule was written down, stood at 47,4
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
  is another programme. The default is programme 1, and the rest are skipped,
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
- **A programme whose channels change.** With `LayoutPolicy::Fixed` the
  programme keeps the channels of its first group; a group with another set is
  flagged and counted in `layout_changes`, the channels it lacks are silent and
  the ones it adds are left out. With `LayoutPolicy::Follow` each group comes
  out with its own channels, flagged where they change and counted in
  `layout_follows`, which is not a fault; a substream that leaves the programme
  is flushed at the group it is missing from, so its last frame is delivered
  without waiting for the pending window. On the command line
  `decode --on-layout-change split` decodes with `Follow` and writes each
  layout to a file of its own (`docs/streaming.md`); `fixed`, and a decode to
  a file without the option, decode with `Fixed`. `--core-only` keeps the
  channels of the first frame's independent substream by the same rule.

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
  that settled it was bit slack, `frame_bytes * 8 - used_bits`: on the 1917
  extract the dependent substream leaves 18 to 1 281 bits unread over 1 875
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
drc-mode=custom-0 drop-delay=true`) on `pi-head-aht384.ec3` converted three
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
angle  walk | sweep-frames | all | <0-63>
chaos  walk | walk:<max> | sweep-frames | all | <0-7>
interp 0 | 1 | alternate
trans  never | always | walk | alternate
reuse  every <n>          # the codes of the block before, where block % n == n - 1
frames all | every <n>    # convert the frames f with f % n == 0, copy the rest
```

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
  21,8 on `pi-head-spx192.ec3`, a 5.1 stream of Dolby's own encoder with 24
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
`The 400 Blows` (1959, AC-3 2.0 at 192 kbit/s) one frame in 1 875 ends three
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

## A frame that will not decode

A frame of the independent substream that will not decode keeps its place. A
frame of silence is written for it, so a decode is as long as its stream and
what follows the frame is where it belongs in time. The silence is a frame of
coefficients that are all zero, taken through the transform like any other:
the frame before it fades out over the block the two share, and the frame
after it fades in over its first. It is what a TrueHD access unit that does
not decode gets (`docs/truehd.md`), and for the same reason.

The frame is counted, `frame.decode`, and its checksum is still read: a frame
that would not decode and fails its checksum is reported as both, which tells
a frame damaged on the way from one that was written so. It says nothing
else. Its level, its downmix and its coding tools are not counted, and the
metadata container that went with its audio is not a second loss: over the
frame the matrices of the frame before hold, and the objects are as long as
the stream. A decode says what it wrote, and exits 7:

```text
Concealed:         2 frames of silence (64.0 ms) where one would not decode, the first frame 212896
```

A frame of a dependent substream that will not decode is left out of its
group, as it was: the programme falls back on its core there, which is the
better audio.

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
stream with no others would leave it at 96 dB. This decoder keeps the
fractions, as FFmpeg's does.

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

For the last three `verify` has no rule yet: laid out as this decoder reads
them, it finds the streams clean and `decode` writes their samples with exit
code 0. The tests hold the commands to exactly that, so that the rules, when
they are written, change it on purpose.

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
taken out.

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

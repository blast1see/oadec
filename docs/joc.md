# JOC format notes

Facts about joint object coding (ETSI TS 103 420 V1.2.1 clause 6 and 7)
that the decoder relies on. Clause numbers refer to that document.

- **What real streams actually use.** Whole-file scan of 49 streams in the
  working directory, sixteen library titles chosen across sources and twelve
  streaming titles, 67 streams carrying JOC between them, **170 722 130 object
  updates**. Sparse 3 540 and coarse 92 550 of those; smooth slope with one data point and steep with
  one account for all of them. **Two data points: zero.** So two of the four
  branches of clause 6.6.5 pseudo-code 6, smooth-2 and steep-2, have still
  never been seen. Downmix configurations: 3 everywhere except three streams at
  0 and **three at 4**. A count of 152 streams in round 19 has 84 at 3, 37 at
  4, 27 at 1 and four at 0; 2 is still unseen. Scanning head clips finds
  none of the rare syntax: the same library scanned three megabytes at a time
  gives zero sparse and zero coarse. Nor is the rare syntax a streaming habit --
  a Blu-ray remux carries sparse matrices, and coarse quantisation
  turns up in eight streams across discs and streaming.
  `docs/audit/evidence/remediation/library-syntax-scan.json`.

- **Where the side information lives.** EMDF payload 14 in the skip fields
  of the E-AC-3 frame, next to the OAMD payload 11 (clause 8.2); both once
  per frame in every stream measured.
- **Huffman trees.** The trees of Annex A.1 are shipped as C tables next to
  the specification (`ts_103420v010201p0.zip`); `tools/gen_joc_tables.py`
  turns them into `crates/oadec-emdf/src/joc_tables.rs`. A child value `c <= 0`
  is the leaf `-c - 1` (clause 6.6.3); every value round-trips in the tests.
- **Differential decoding** (clause 6.6.2): dense matrices start from 48
  (coarse) or 96 (fine) and accumulate modulo 96/192 across bands.

  **Sparse mode is printed wrong, in three places.** Pseudo-code 2 puts the
  offset 50/100 on the channels a band does not select, forms the channel
  index of band `pb` as `(joc_channel_idx[pb-1] + joc_channel_idx[pb]) % nch`
  from the *transmitted* previous value, and accumulates the selected
  channel's coefficient from `joc_mix_mtx_q[ch][pb-1]`, which is that same
  offset whenever the previous band chose a different channel. All three are
  wrong, and each only becomes measurable once the one before it is fixed.

  50 and 100 do not dequantise to zero. Clause 6.6.4 gives
  `(q - nquant/2) * 820 / (4096 (1 + quant_idx))`, so 50 and 100 both come out
  at 0,4004 — an unselected channel would contribute four tenths of a downmix
  channel to every object, which is the opposite of what "sparse" means. The
  code that dequantises to zero is 48/96, the same value dense mode starts
  from. The index accumulates from the *resolved* previous index, not the
  transmitted one. And the coefficient chain runs unbroken across the bands
  whatever channel each one selects, the way dense mode's per-channel chain
  does, instead of restarting at the offset every time the channel changes.

  The seed of that chain is the printed 50/100 and stays there. Reading it as
  48/96, so that sparse and dense start from the same place, is the obvious
  fourth correction and it is wrong: the sparse frames of one clip fall from
  53 dB to −0,4 dB. One constant, two uses, and only one of them misprinted.

  **The first band's index takes no modulo.** Clause 6.6.2 applies
  `% joc_num_channels` from the second parameter band on and not to the first,
  where three transmitted bits can name a channel a five-channel downmix does
  not have. Such a band selects none of them and every channel keeps its
  unselected value; wrapping it onto a real channel would invent one. It cannot
  happen on conforming material — all 150 sparse objects in the library
  transmit 0 to 4 with five channels, and all five sparse clips decode
  byte-identically either way — so this is malformed-stream behaviour and is
  pinned by a unit test rather than measured.

  Measured against Dolby's object decoder on **all** the sparse material there
  was then: 150 object updates in ten frames of three streaming titles, out of
  32 493 245 object updates in the whole library. Five clips, each cut around
  the frames `verify --json` names. The number below is the worst sparse frame
  of a clip against that same clip's own median away from those frames, so it
  compares the sparse frames with the ordinary frames of the same decode of the
  same material:

  | clip | sparse frames | as printed | + zero gain and resolved index | + unbroken chain |
  |---|---|---:|---:|---:|
  | title-068 A | 1 | −36,9 dB | −13,8 dB | **−9,9 dB** |
  | title-068 B | 2 | −71,3 dB | −12,1 dB | **−4,7 dB** |
  | title-068 C | 1 | −46,3 dB | −19,7 dB | **−5,7 dB** |
  | title-080 | 5 | −75,2 dB | −50,1 dB | **−9,2 dB** |
  | title-150 | 1 | −58,7 dB | −10,7 dB | **−4,9 dB** |

  title-080 is where the third correction shows: two corrections leave its
  five frames 50 dB down, all three bring them to 9. In absolute terms the
  sparse frames end up at 34,6 to 68,4 dB against clip levels of 44 to 60.
  `--sparse-as-printed` restores the printed reading, and a stream with no
  sparse object is bit-identical under all three. Evidence:
  `docs/audit/evidence/remediation/sparse-differential.json`.

  **Settled on material that separates sparse from steep.** The streaming
  collection carries 3 375 sparse objects where the whole corpus before it had
  150, and one clip of title-069 holds 825 of them in 55 frames with **no
  steep object anywhere in it**. The printed reading puts those frames at
  −3,92 dB median against Dolby where the rest of the clip is 45,96; all three
  corrections put them at **46,78 dB against 46,69** -- the level of the clip.
  There is nothing left to explain in sparse decoding.

  The frame that stayed short in the narrower evidence is the one that is also
  steep, with offset 23, and its two-slot residual belongs to that combination.
  `docs/audit/evidence/remediation/sparse-settled.json`.
- **Dequantization** (clause 6.6.4): `(q - nquant/2) * 820 / (4096 (1 +
  quant_idx))`, range about ±9.6.
- **Band mapping** (table 54): 23/15/12/9/7/5/3/1 parameter bands over the
  64 QMF subbands; `band_map` in `oadec-joc` reproduces the table's example
  (15 bands, subband 24 → band 13).
- **Interpolation** (clause 6.6.5): smooth slope interpolates from the
  previous frame's last data point over the 24 time slots of a six-block
  frame (12 + 12 with two data points); steep slope switches at the
  transmitted slot offset. Objects absent from a payload keep their matrix.

  **The steep switch is one slot late as printed.** Clause 6.3.4.4 defines
  `joc_offset_ts = joc_offset_ts_bits + 1`, so the offset is one-based: the
  smallest value it can carry names the first time slot. The `ts` of
  clause 6.6.5 counts from zero, and its pseudo-code compares the two
  directly — `if (ts < joc_offset_ts)` — which holds the previous matrix for
  one slot too many. Dolby's decoder switches at the slot the offset names,
  which is `ts < joc_offset_ts - 1`.

  Measured against Dolby's object decoder on ten titles. Six carry steep
  objects; four are the negative control and are bit-identical either way,
  because the reading cannot reach a stream that has none. The sixth is a
  streaming encode rather than a disc remux.

  | title | steep objects | worst, as printed | worst, corrected | median |
  |---|---:|---:|---:|---|
  | title-080 | 195 | 25,24 dB | **49,93 dB** | 47,76 → 65,44 |
  | title-177 | 840 | 26,77 dB | **35,12 dB** | 37,89 → 39,34 |
  | title-157 | 30 | 40,75 dB | **43,62 dB** | 46,79 → 53,79 |
  | title-150 | 105 | 36,21 dB | 36,21 dB | unchanged |
  | title-068 | 30 | 50,51 dB | 50,51 dB | unchanged |
  | title-069 | 1 020 | 21,74 dB | **30,30 dB** | 27,11 → 36,70 |

  Per frame it is sharper still: of title-080's 13 frames with steep
  objects, four were damaged and nine were already right — 33,82 → 63,29 and
  32,54 → 63,99 and 34,09 → 64,37 and 48,50 → 63,39 dB, the rest identical.
  title-157's frame 581 goes 23,51 → 58,90 dB. The switch position is a discrete
  parameter and its optimum is sharp: sweeping it over ±3 slots gives 24,7,
  27,1, **49,9**, 25,2, 21,6 and 19,3 dB. Where the two matrices at the switch
  are nearly equal the reading is inert, which is why two titles with steep
  objects do not move at all: they differ by 1,5·10⁻⁴ and 1,1·10⁻⁶ at most.

  Steep is not rare — 737 503 of 32 493 245 object updates, 2,3 per cent.
  `--steep-as-printed` restores the printed reading for measurement, and the
  unit tests pin both. Evidence:
  `docs/audit/evidence/remediation/steep-offset-differential.json`.
- **QMF bank** (clause 7): 64 bands, 640-tap prototype QWIN, analysis
  `Q[sb] = sum_j u[j] exp(i pi (sb + 1/2)(j - 1/2)/64)`. The synthesis phase
  must be `(j - 2n + 1/2)` as in the matrix equation of clause 7.3, not the
  `(2j - 2n - 1)` of its pseudo-code; only the former reconstructs (78 dB).
  Analysis plus synthesis delays by 577 samples.

  **The bank is near-perfect reconstruction, and 75,7 dB is its floor.**
  Analysis straight into synthesis, nothing between them, gives back a sine
  of 997 Hz under noise at 75,72 dB, white noise at 78,3 and single tones
  from 55 Hz to 20 kHz at 75,2 to 87,2. An independent model of clauses 7.2
  and 7.3 in numpy, with the same QWIN, gives the same 75,71 dB, so it is the
  bank and not this implementation of it. Nor is it the rounding of the
  window: QWIN moved by one f32 step at random, or rounded to f32 again,
  changes the figure in the second decimal at most. What is left is the
  prototype itself: the gain of the round trip ripples with frequency by
  ±0,0014 dB (1,6·10⁻⁴), and after the best gain 78 to 98 dB remain. One
  sample of delay either side of 577 costs 70 dB. So no JOC object can be
  nearer than about 76 dB to the core channel it is made of, whatever the
  matrix: the tests of configurations 1 and 2 hold an object to the same
  channel through the bank, which leaves the matrix alone between them, and
  report the distance to the core beside it
  (`docs/audit/evidence/round-4-2026-11/p2-joc-configurations.json`).
- **Matrix alignment.** Clause 6.6.6 multiplies the subband samples of time
  slot `ts` by the matrix of time slot `ts` and says nothing about the filter
  bank that produced them. Taken literally that is ten time slots out.
  Measured against the object output of the Dolby decoder on three titles
  from three encoders, the matrix of slot `ts` belongs with the subband
  samples the analysis bank produces ten slots earlier. On the mean over
  objects the optimum is symmetric and about 1 dB per slot: sweeping the
  offset against Dolby's objects gives 37,2 dB at 0, 47,2 at 9, 48,2 at 10,
  47,2 at 11 and 38,5 at 18, 11 dB better than the literal reading; a second,
  independent guard on a clip the constant was never fitted to gave 44,7 dB
  in use against 42,0 and 41,8 one slot either side. Ten slots is 640
  samples, the length of the analysis prototype, and it is what the operator
  on the lowest subband delays by (below). A decoder that holds every subband
  back by that filter and applies the matrix of a slot to what the filter
  hands over in that slot comes to this alignment and no other, and that is
  how this one is built since the operator was measured: the samples are held
  back ten slots and the matrices not at all. The guard stands at 46,2 dB in
  use against 42,0 and 41,8. Reading the clause literally costs 11 dB on the
  mean and far more on the objects whose bands the core decode gets exactly,
  which no channel-domain comparison can see.
- **Downmix configurations 3 and 4** (table 47, "with 90 degree phase
  shift") carry the surround pair phase-shifted. Clause 6.6 says nothing
  more, and what the shift is the standard never says at all. Rotating Ls
  and Rs by −j in the QMF domain is right in every subband but the lowest,
  where our objects and the Dolby decoder's agree to the dither floor. It is
  wrong in the lowest: subband 0 spans 0 to 375 Hz, so it straddles direct
  current, the image of the negative frequencies of a real signal sits inside
  its passband, and one rotation turns both halves the same way so that they
  cancel. The loss reaches 14 dB below 50 Hz.

  What Dolby does there is a filter across time slots, and it is measured.
  One time slot of delay in a subband is 64 output samples exactly, and a
  decode is linear in the taps of a filter put on the lowest subband of the
  two channels. So the taps can be solved for: decode a stream with no filter
  there and then with one tap at a time, and take the combination of those
  that comes closest to the objects Dolby's decoder writes for the stream,
  below 450 Hz, by least squares. `tools/gen_joc_quadrature.py` does that,
  and the hidden `--joc-low-fir` is what lets it: it puts an operator from a
  file in the place of the measured one. Fourteen streams of a library, ten
  of configuration 3 and four of configuration 4, forty seconds of each, give
  the same 21 complex taps, the same either side of the middle one. Half a
  stream alone gives them to a hundred-thousandth, and most halves to a few
  parts in ten million, wherever what goes through the operator is more than
  a ten-thousandth of what the objects have below 450 Hz; one half of the 28
  has next to nothing there and says nothing. The taps of all fourteen
  together leave that band 96,3 to 130,5 dB from Dolby's, 121,1 at the
  median. Nothing less does: held to 19 taps the median is 62,1 dB, to 17
  taps 52,7, to real taps 13,3. `quadrature.rs` carries the taps as they
  were measured; no closed form was found for them.

  From 169 Hz up the operator is the turn by −j of the other subbands, to
  four parts in a thousand, on the image of the negative frequencies as on
  the signal. Below, it is no turn: 1,0022 − 2,4512j at direct current.
  Signal and image meet again in the synthesis, and a real tone comes through
  at its own level, within a third of a per cent, with a phase that goes from
  nothing at direct current through 45 degrees at 25 Hz to the quarter turn
  at 80 Hz. The operator reaches ten slots either side of its middle, and
  those are the ten slots of the matrix alignment above.

  Until 2026-11 the decoder carried something else there: the turn, and a
  real filter of 37 taps fitted between two readings (rotate every subband,
  rotate every subband but the lowest) on three titles. It does to a steady
  real tone what the measured operator does, to 0,2 degrees and 0,6 per cent,
  which is why it measured well on what it was fitted to, and it is another
  operator all the same: 1 at direct current, where the measured one is
  1,0022 − 2,4512j. Within the 21 slots nothing of its form, a turn and a
  real correction times 1 + j, comes nearer to Dolby than 31,9 dB at the
  median. `--flat-quadrature` and the hidden `--joc-low-band untouched` are
  the two readings, kept for measurement.
  Configuration 4 behaves like 3, and that is now measured rather than assumed:
  five library tracks carry it, and the objects of one of them come out at
  50,13 dB worst against Dolby's. Configurations 1 and 2 occur in no track of the library --
  0 of the 118 that carry JOC, across 111 films and 226 Dolby tracks.


  **What each leaves, over a library.** `tools/joc_bands.py` compares two
  decodes of the objects of a stream band by band of 375 Hz, and gives the
  ratio after the best linear fit beside the plain one. Over the 127 tracks
  of a library that Dolby's decoder gives objects for, forty seconds of
  each, with our dither left out, the filter of 37 taps left the lowest band
  at 55,9 dB at the median where the bands from 375 Hz to 9 kHz were at
  71,4, more than 10 dB short of them on 71 tracks and more than 20 dB on 36.
  The best filter on an object gained 1,9 dB of that, so the distance was not
  a gain or a delay of what was written, and inside the band it was largest
  at the bottom: 27,9 dB at 6 Hz and 48,5 at 53 Hz
  (`docs/audit/evidence/engine-round-2026-11/48-where-the-objects-are-far-from-dolby.json`).

  With the measured operator the same tracks stand at 115,2 dB in the lowest
  band at the median, 106,8 to 124,5 between the quarters, and at 90,2 dB at
  6 Hz. That is where the LFE of those tracks is, 115,9 dB, which comes of
  the core and goes through nothing of JOC: over every object heard the
  median is 116,0. The lowest band is short of the bands above it by more
  than 10 dB on no track. The band next to it, 375 to 750 Hz, gains 36,5 dB
  at the median, the whole band stands at 53,5 dB against 49,3, and with
  our dither at 50,8 against 47,0. Of the 1080 objects heard none is
  further from Dolby's than it was, in the lowest band or over the whole
  band.

  **With Dolby's dither in the core.** Above the lowest bands what was left
  between the two decoders was the dither of the mantissas without bits,
  which each drew for itself. The core draws the values Dolby's decoder
  draws since they were read off it (`docs/eac3.md`), and the objects are
  made of the core. Over the same tracks, forty seconds of each, with the
  dither on as a decode has it: the whole band stands at 104,2 dB at the
  median, 96,2 to 112,4 between the quarters, where it stood at 52,3; the
  band at 12 kHz at 74,1 where it stood at 42,0, and the band at 18 kHz at
  61,4 where it stood at -2,8. Every one of the 1080 objects heard on the
  127 tracks is nearer to Dolby's over the whole band than it was.
  `docs/audit/evidence/engine-round-2026-11/51-the-dither-dolbys-decoder-draws.json`.

  **What the figures at 12 and 18 kHz measure (round 10).** They are the
  rounding of the output, not a difference of the decoders. A DAMF set holds
  24-bit samples and Dolby's object decode is 32-bit float; rounding to 24
  bits leaves a white error of -167,3 dBFS in every band of 375 Hz, and the
  signal of a film is 55 to 110 dB lower at 12 and 18 kHz than at the bottom
  of the band. Over 27 cuts of broadcast streams, Dolby's own output rounded
  to 24 bits stands as far from itself, band by band, as our DAMF objects
  stand from it: 57,8 against 57,8 dB at 12 kHz and 42,8 against 42,8 at 18
  kHz at the median, 0,23 dB apart at most. Taken before the rounding
  (`--joc-tap`), the objects are 124 to 136 dB from Dolby's over the whole
  band, 97,2 dB at 12 kHz and 78,7 at 18 kHz at the median, and what is left
  is white as well: about 17 dB above one rounding of the object to a 32-bit
  float, in the low bands as in the high, the floor of arithmetic in 32-bit
  floats. Nothing of the decode differs at the top of the band, so nothing
  is corrected there. `tools/joc_bands.py --format-floor` gives the 24-bit
  ceiling beside every ratio it measures.
  `docs/audit/evidence/round-10-2026-12/i6-high-bands.json`.

  **When the metadata applies (round 10).** An update is `smploffst`
  samples past the first sample of its syncframe (TS 102 366 clause
  H.2.2.3.2), plus `sample_offset` and 32 per `block_offset_factor` inside
  the payload, and every frame adds 1 536 (TS 103 420 clause 5.3.2); neither
  document takes anything off for the decoder. The objects drop the 256
  samples of the decoder delay, which puts output sample `n·1536` at the
  first sample of frame `n` as the encoder read it; the events are placed on
  that timeline. Until this round the delay came off the events as well, and
  each was 256 samples early: the same encoder's TrueHD and JOC encodes of
  one programme (28 scenes, DEE 6.5.4) said times 256 apart for 284 events
  of 284, while the objects' audio of the two decodes is aligned at lag 0.
  Dolby's reference player agrees once its decoder keeps its delay: with
  `drop-delay` off it applies the events at +255 (to within 16 samples) of
  where the decode used to put them. With `drop-delay` on it trims about
  1 473 samples off the audio and nothing off the metadata, so its events
  then come about a frame later than the content; a reference taken that
  way has to allow for it.

  **On tracks that were in no corpus.** The operator, the place of the clip
  gain and the dither were each read off what Dolby's decoder writes for
  streams of one library, and measured on that library. Four whole tracks of
  streaming services at 768 kbit/s came after all of it, which nothing here
  had read. Each was cut twice, forty seconds from its head and the forty in
  which its clip gain is most at work, and held to Dolby's object decode the
  same way. The two decoders are at the same sample in all eight excerpts.
  The median object of an excerpt stands at 101,9 to 117,5 dB over the whole
  band and at 118,2 to 131,5 in the lowest band, and the LFE at 113,4 to
  128,0. The stretches with the gain at work, up to 198 frames of 1 250 with
  a gain other than 1 and fourteen different gains, stand no lower than the
  heads. Of 105 objects two are under 90 dB over the whole band, at 60,8 and
  73,3, both in the head of one track.
  `docs/audit/evidence/engine-round-2026-11/61-tracks-that-were-in-no-corpus.json`.

  **The core the objects are made of is the plain one.** Decoding an E-AC-3
  stream to channels, Dolby's decoders decorrelate the channels above the
  coupling begin frequency (`docs/eac3.md`), which this decoder does only with
  the experimental `--decorrelate`.
  Decoding it to objects, they do not. A JOC stream whose core uses coupling
  stands at -0,9 to 4,5 dB from this decoder's in two bands of the coupled
  region of four of its five channels, and at 43 and 23 dB in the fifth,
  which is not decorrelated; its eleven objects stand at 42 to 48 and at 17
  to 25 dB in the same two bands.
  `docs/audit/evidence/engine-round-2026-11/52-what-dolbys-decoders-do-to-coupled-channels.json`.

  Fourteen tracks stayed under 90 dB in the lowest band with it, and they
  are the fourteen whose clip gain changes within the forty seconds: this
  decoder stepped the gain where the objects left it, 1 216 samples before
  Dolby's decoder begins to move it. The shorter hold of the operator had
  moved that step 512 samples later, nearer to where Dolby has it: on thirteen
  of the fourteen the bands above the lowest gained by it, 1,4 dB at the
  median of the fourteen, and on one they lost 1,3 dB. The clip gain below is
  what was left of them.
  `docs/audit/evidence/engine-round-2026-11/49-the-operator-on-the-lowest-subband.json`.
- **Configuration 0 is rare, and Dolby does upmix it.** The first two seen were
  a hybrid disc remux and a second remux; round 19 counts four in 152 streams.
  Dolby gives the first six channels rather than sixteen objects --
  `Channel-based decoding joc_enable(1), jocd_out_mode(1)` -- and that single
  observation used to carry the claim that the configuration itself turns its
  upmix off. It does not. Dolby decodes **the second's** configuration 0 to
  sixteen objects, and ours agree with its to **52,44 dB** at worst and 54,38
  median, the closest agreement of any title measured here, with an
  inter-object correlation structure identical to four decimal places. So
  whatever makes Dolby refuse the first belongs to that stream. oadec follows
  clause 6.6, which draws no distinction, and reconstructs the objects either
  way. `docs/audit/evidence/remediation/configuration-0-vs-dolby.json`.

  **Relabelling does not test this, and neither does any other in-place
  rewrite.** A configuration 3 stream relabelled as 0 also drops to six
  channels, and so does a configuration 0 stream relabelled as 3 -- but a
  decoder that discards a JOC payload falls back to the core's six channels
  too, and Dolby discards any payload that has been rewritten. Rewriting
  `joc_offset_ts_bits` to 4 and to 12 moves Dolby's output away from the
  original by exactly the same distance in every frame, to one decimal, while
  the three frames the tool happened not to change come back bit-identical; and
  a sweep of our own switch position against Dolby's decode of a rewritten
  stream has no optimum, rising monotonically to 60,95 dB where our switch
  stops firing at all. Dolby holds the previous matrix on a rewritten payload.
  The likely mechanism is the EMDF protection words, which clause H.2.2.4.3 of
  TS 102 366 leaves implementation-dependent and which no third party can
  recompute. Frame-level rewriting was fine in Reference Player 3.2.0 --
  `eac3-ecpl-inject` redoes the same frame check and 3.2.0 decodes its output
  normally -- so it is the container that is protected. Version 4.3 refuses
  such a stream where its source carries Evolution data
  (`docs/dolby-tools.md`).
  `docs/audit/evidence/remediation/payload-rewrite-rejected.json`.
- **The seven-channel configurations do not all end in the same pair.**
  Table 47 gives the downmix channels: configuration 1 ends `Lb, Rb`, the rear
  surround pair that table E.1.4 of TS 102 366 calls `Lrs` and `Rrs`, while
  configurations 2 and 4 end `Tfl, Tfr`, the top front pair it calls `Vhl` and
  `Vhr`. Reading all three as if they ended in the rear pair leaves a real
  stream's height channels unmapped, and every configuration 4 stream found so
  far is exactly that shape: an AC-3 core plus an E-AC-3 dependent substream
  with `chanmap` 0xa010, giving `L C R Ls Rs LFE Vhl Vhr`. The order within the
  pair is measured, not assumed: swapping `Tfl` and `Tfr` costs 29 dB in a
  window where the height channels carry signal -- and nothing at all in one
  where they are digitally silent, which is where the comparison tool's default
  window happens to fall on that title.

  Table 53 names `joc_channel_idx` 5 and 6 "Left Back" and "Right Back"
  whenever there are seven channels, configuration 2 and 4 included, where
  table 47 makes the same two inputs the top front pair. The index counts
  inputs, so it is table 47 that says what they are. A programme that lacks
  a downmix channel is refused by the names of table 47
  (`MissingDownmix`: configuration 2 over a 7.1 programme lacks `Tfl, Tfr`),
  and `eac3-joc-config` refuses to relabel a payload with a configuration of
  another channel count, because `joc_data` is coded per channel and a
  five-channel payload read as seven is no matrix at all.

- **Configurations 1 and 2 were first checked on authored streams against
  the standard.** No library stream carried either then, and Dolby's decoder
  refuses a rewritten payload (above). Configuration 1 has since been found
  in demonstration streams, and five short samples of it were rendered and
  compared with Dolby's renderer (`docs/eac3.md`, *JOC object rendering from a
  7.1 programme*). Configuration 2 still has no stream. The authored check: payloads written by a
  writer of the test support that shares no code with the parser, from the
  syntax of clause 6.2, put into two carriers -- the 7.1 fixture for
  configuration 1, and `joc-512-tones.ec3`, a 5.1.2 stream with an AC-3 core
  that `dee_ddpjoc_encoder --encoder bluray` writes as configuration 4 and the
  tests relabel 2 -- and `tools/joc_reference.py`, clauses 6.5 and 6.6 written
  down in Python. The f64 values between the quantized matrix and the subband
  samples of the objects (dequantization, table 54, interpolation in all four
  branches over all 24 slots, the matrix applied) agree with it within 10⁻¹²
  over thirteen cases that cover the shapes of matrix, the two codings and
  quantizations, every band count and both configurations
  (`crates/oadec-engine/tests/joc_configs.rs`). Neither configuration carries
  the phase shift, so no input goes through the operator of configurations
  3 and 4; every input is held back by its reach all the same, which is what
  keeps the matrix alignment one for all five configurations.

  **The whole chain, from the transmitted symbols.** The same reference makes
  the matrices of a stream for the numpy model of the banks
  (`tools/joc_qmf_reference.py --payloads`), which until then took them from a
  dump of oadec's own. On six authored streams (configurations 1, 2 and 4, one
  object and sixteen, every coding, slope and number of data points mixed,
  with absent objects and frames without a payload), the matrices of the
  decode are within 5·10⁻¹⁶ of the reference's and the objects 284 to 285 dB
  from the model's, where 120 dB is asked. What the chain still takes from
  oadec is the core it starts from, which core channel each input is and
  whether it carries the phase shift, and the delay of the objects. Two things
  in it are measurements and not the standard: the operator on the lowest
  subband, and that the matrix of a slot meets samples held back by the reach
  of that operator. `crates/oadec-engine/tests/joc_chain.rs` says how the
  streams are made, and holds the matrices of a decode to the reference's in
  every test run.

- **The formats on the way.** The core decoder works in 64-bit float and hands
  its samples over in 32 bits, half a unit in the last place at most
  (2⁻²⁴ of the sample). The object path is 64-bit float throughout. An object
  sample becomes a 24-bit one within half a step, 2⁻²⁴ of full scale, away
  from zero from the middle of two, and held to the range past full scale
  (`joc_chain.rs`, against the 64-bit samples of the same decode). What a
  render adds is in [render.md](render.md#the-arithmetic).

- **Two data points take the one-point readings, unmeasured.** No stream has
  two data points, so the measured steep switch `ts < joc_offset_ts - 1` is
  carried to the second offset as it stands, and smooth interpolation with two
  points follows pseudo-code 6 as printed: halfway in twelve slots from the
  previous matrix to the first point, then in twelve to the second. The
  reference computes both steep readings and the tests pin the carried one;
  it is a reading, and the first stream with two data points is what can
  confirm it.

- **Open: refusing an offset the frame cannot hold.** A raw
  `joc_offset_ts_bits` above 23 names a slot past the 24 of a six-block frame,
  and two data points whose offsets do not increase have no order to switch
  in. oadec decodes both as the pseudo-code falls (the switch never fires in
  the frame, or the first point is never reached and the second follows the
  previous matrix directly) and reports nothing. The evidence that a
  conforming stream never does either is static only -- no stream carries
  them -- so refusing them, and what to hold instead, is left for when there
  is material to measure the choice on.
- **Clip gain** (clause 6.3.3.2): `(1 + y/32) 2^(x-4)`, over [1; 8,75]. The
  standard defines the value and never uses it again: the word does not
  appear in clause 6.6, which specifies the whole decode. It is the gain the
  encoder took off the downmix, and the decoder puts it back on the objects.

  Measured, because the standard would not say. The same Atmos master was
  encoded twice, once as it stands and once scaled by exactly three. The
  unscaled encode carries 1,000 in all 3 305 frames; the scaled one carries
  360 frames from 1,031 to 1,813. Decoding both cores and taking the
  per-frame ratio gives `scale / clipgain` in every bucket:

  | clip gain | frames | hot/ref | x gain |
  |---|---:|---:|---:|
  | 1,0000 | 408 | 2,9995 | 2,9995 |
  | 1,0312 | 125 | 2,9100 | 3,0009 |
  | 1,0625 | 110 | 2,8234 | 2,9999 |
  | 1,0938 | 30 | 2,7422 | 2,9992 |
  | 1,3125 | 3 | 2,2866 | 3,0011 |

  All six coded channels follow it, LFE included, each within 0,3 % of three.
  So oadec multiplies the object program, bed and objects alike, by the clip
  gain, and leaves the backwards-compatible core exactly as coded.
  `--no-clip-gain` turns it off.

  Where it is multiplied back, and how it gets from one value to the next,
  was read off the object output of Dolby's decoder, which is run as it
  stands (`tools/joc_clip_gain.py`). The decode without the gain is what the
  gain is applied to, so Dolby's objects over it are the gain as Dolby applies
  it, and around a change that stands alone they show the way from one value
  to the other. Forty seconds of a film in which the gain takes
  39 values and changes at 76 frames have 65 such changes. In steps of 16
  samples, counted from the first sample the frame with the new gain decodes
  to, the LFE is 0,029, 0,092 and 0,154 of the way in the first three steps,
  0,967 in the sixteenth, and there from sample 256: a straight line over the
  first 256 samples of the frame, from the gain of the frame before. Where
  the gain holds it is the value of the payload, to four parts in a million
  in every one of 1 255 frames. The objects give the same line
  (0,033, 0,085, 0,154 and on to 0,961).

  The line does not say where in the decoder the gain is. Put on what leaves
  the decoder, with that line, it brings the LFE of the stream to Dolby's
  (135,8 dB) and the lowest band of the objects only to 57,1 dB, short of
  the bands above it: the objects are made of the downmix by a filter bank
  and, in the lowest subband, by a filter 21 slots long, and a gain that
  moves is not the same thing in front of them and behind. Put into the
  downmix as the core decodes it, before the objects are made of it, it
  brings the lowest band of the objects of that stream to 125,9 dB from
  Dolby's, where the step left 31,0. That is where oadec puts it, and what
  its own objects then show of the gain is what Dolby's show, step for step.

  Over the 127 tracks of the library the fourteen whose gain changes stood at
  49,0 dB in the lowest band at the median and 45,0 over the whole band, and
  stand at 126,4 and 58,5; their LFE went from 59,2 to 139,2 dB. The
  lowest band is under 90 dB on no track where it was on 14. Every figure
  of the other 113 tracks is what it was.

  The last samples of an object are what the banks still hold when the last
  frame is in. They came without the gain while it was put on frame by frame
  where the objects left the decoder; made of a downmix that has the gain,
  they have it.
  `docs/audit/evidence/engine-round-2026-11/50-the-clip-gain-in-the-downmix.json`.

  Two other readings are refuted. It is not a matrix range extender: the peak
  quantized coefficient already sits at the 9,61 ceiling when the gain is 1,
  and gain times peak runs past the ceiling when it is not. It is not
  unrelated to level: on a two-hour streaming title the mean core peak is
  0,091 where the gain is 1 and 0,38 to 0,74 where it is not, with the
  maximum pinned at full scale in every bucket.
- **The sequence counter, a splice and a gap** (clause 6.3.3.3).
  `joc_seq_count` goes up by one every frame and wraps from 1 023 to 1; zero
  marks the first frame of a bitstream or the first frame after a splice. The
  clause says no more. Under `--joc-compat standard`, oadec starts the first
  frame from a zero history as in clause 6.6.5 and does the same after a
  splice: the matrices from before a
  zero after the first frame are forgotten and the frame that restarts the
  counter ramps from zero. A counter that skips without a zero (a gap) is
  counted (`splices:` on stderr, `seq_count_gaps` in `verify --json`), its
  place and length are [told](eac3.md#what-is-missing-from-the-stream), and it
  changes nothing, and 1 023 followed by 1 is no event at all. A frame that is
  there and lost its payload, or whose payload is not used, had its number: the
  payload after it follows on, and is no gap.

  `--joc-compat dolby` (`decode --format damf` or `adm`, or `--render`, of an
  E-AC-3 stream)
  follows Dolby's object decoder instead, Dolby Reference Player 4.3, and is
  the default since round 10. Until then it was an option and `standard` the
  default, on the ground that one build of one decoder is not a standard. It
  became the default once each of its three rules had met Dolby's decoder on
  material it was not fitted to: the first frame in two sealed exams on
  held-out titles (round 9, and round 10 with 153 of 153 objects, below), a
  splice on 14 of 14 joins and a gap on 9 of 9 in round 8 (matched, the
  class of each row unresolved, as the table says), a run of zeros measured
  there too. A stream played back through a Dolby decoder starts,
  and resumes after a splice or a gap, as `dolby` decodes it.
  `--joc-compat standard` stays, for the decode that is TS 103 420 as
  printed: clause 6.6.5 starts every stream and every splice from a zero
  history and makes a gap no event, and that letter of the standard, which
  the rules of `dolby` part from where no measurement of a second decoder
  stands behind them, is what `standard` keeps. These are also the three rules
  of oadec 0.12.0 and earlier. Other defaults have changed since, such as
  [the fill of `--aht-coupling-fill`](eac3.md), the warp mode and the trims of
  an object file, so the option alone does not give the files of 0.12.0. `dolby` changes three rules and
  nothing else. What each rests on is said beside it: *measured* is a
  preregistered row that came out for the rule; *matched* is a rule whose
  candidate met Dolby's output in every event of its row while the row's
  preregistered class stayed unresolved; *not measured* is a choice no
  measurement has reached. The rows of round 8 are in
  `docs/audit/evidence/round-8-2026-12/m9-joc.json`.

  | event | `standard` | `dolby` (default) |
  |---|---|---|
  | first frame | ramps from the zero history | starts from its own first data point (measured, round 7, M7.1b) |
  | a zero after the first frame | history forgotten, the frame ramps from zero | the frame is muted: a zero matrix in every slot, banks untouched (matched, round 8, M9.2: 14 of 14 splices at 95.7 dB or more) |
  | a run of zeros | each zero as a splice | every frame of the run muted (measured, round 8, M9.4: Dolby's objects are exact zeros over `[J − 897, J_l + 64)` below, at the start of a stream and in its middle) |
  | the frame after a muted one | -- | starts from the muted frame's own last data point (matched, M9.2); after a run of zeros, from the last muted frame's (not measured) |
  | an object the muted frame does not carry | -- | keeps the history it had (not measured) |
  | gap | counted only | history forgotten, the frame after the gap ramps from zero; nothing muted, banks untouched (matched, round 8, M9.3: 9 of 9 gaps at 96.8 dB or more; an object the frame does not carry: not measured) |

  Where the two can differ follows from the constants, before any sample is
  read. Object sample `i` is synthesis output sample `i + 1473`
  (`DECODER_DELAY` 256 + `DELAY` 577 + the 640-sample hold of the lowest
  subband operator), and the synthesis window of time slot `g` reaches
  synthesis samples `64 g + 1` to `64 g + 639` (its first tap is zero), so
  slot `g` reaches object samples `64 g − 1472` to `64 g − 834`. A frame
  differs in the slots whose matrix leans on its history; `J = 1536 k` is the
  first sample of frame `k`, and a steep switch is at slot
  `s = joc_offset_ts − 1` (`--steep-as-printed`: one slot later):

  - the first frame: smooth with one data point, `[0, 575)` (slot 23 meets
    the data point); smooth with two, nothing (slots 0 to 10 lean on the
    history, and slot 10 reaches no object sample); steep with one data
    point or two, the slots before the first switch, so nothing when
    `s ≤ 14`, `[0, 64 s − 897)` for `15 ≤ s ≤ 23`, and `[0, 639)` when the
    frame never reaches its switch (`s ≥ 24`);
  - a zero, or a run of zeros from frame `k` to frame `l`:
    `[J − 1472, J_l + 638]`. Each object is exact zeros over
    `[J − 897, J_l + 64)`, `(l − k + 1) · 1536 − 575` samples, with signal on
    either side;
  - a gap at frame `k`: `[J − 1472, J + 574]`, up to `J + 638` when the frame
    never reaches its steep switch;
  - an object not carried by the frame that decides its history -- the last
    frame of the zero or of the run, the frame after a gap -- holds a history
    in one mode the other has forgotten, and the two part until the next
    frame `m` that carries it meets its data point: to `J_m + 574`, or
    `J_m + 638` when frame `m` never reaches its steep switch, however many
    frames in a row leave the object out (to the end of the stream if none
    carries it again).

  The lowest subband of the channels with the 90-degree phase shift carries
  what preceded a splice through the operator on it up to `J + 1214` in
  either mode, since neither clears the banks; the core is the same in both.

  `dolby` writes the mode and its rules into the loss report as `policy`,
  given or not. Given on the command line, it says so on stderr too
  (`joc compat: dolby (the first frame, a splice and a gap decoded as Dolby
  Reference Player 4.3 was measured to behave)`) once the first frame has
  passed its checks and the output is open; as the default it says nothing
  of itself, as `standard` never did. On a decode that makes no JOC objects
  -- a TrueHD stream, a decode to samples -- a mode given is not refused (but
  `--metadata-only` refuses it for either codec, exit 2), so that one command line serves a batch; `dolby` and `dolby-unmuted` say in one line that they change
  nothing, ahead of the first thing the decode says (or after the decode, if
  it says nothing), and nothing else changes. The default there says
  nothing. A run refused by the command line, or by the decode once it has
  read what the stream is, says neither line. `standard` says
  nothing of itself and writes no `policy` into the loss report. The library takes the mode through
  `api::decode_objects_with`. `JocCompat::default()` is `dolby`, and
  `api::decode_objects` (with `calls::decode_objects`, `eac3_objects::run`
  and `eac3_objects::write`) decodes as `dolby` and says nothing of it, as
  the command line does; a program that wants the three rules of 0.12.0
  asks for `JocCompat::Standard`. The measuring tap (`TapOptions::default()`) keeps
  the standard's three rules: a measurement is told what it measures. The measuring example `examples/joc_tap.rs`
  takes `--joc-compat` and, one rule at a time, `--splice
  reset-ramp|mute-keep-own` and `--gap ignore|reset-ramp`, and records in its
  dump what each frame codes of each object. With `--leading-channels`
  (`TapOptions::leading_channels`, and `--joc-tap-leading-channels` beside
  `--joc-tap`) it takes a stream that begins with channels alone, which it
  refuses otherwise, from its first frame: no object has a matrix up to the
  first payload, and the objects come in with their own matrix at once, as in
  a render, whatever the three rules are. `index.json` then has
  `frames_before_objects`; `tools/joc_discontinuity.py`
  rebuilds the objects around an event under each candidate rule from a dump
  of the decode, and refuses what that dump cannot give: a frame that never
  reaches its steep switch, an object absent from the frames it rebuilds, a
  run of zeros.

  `--joc-compat dolby-unmuted` (round 10) is the way between the two: the
  first frame and a gap as `dolby` has them, a zero of the counter after the
  first frame as `standard` has it -- the history forgotten and the frame
  ramped from zero, nothing muted. A splice in `dolby` leaves every object
  silent for some 20 ms, as Dolby's decoder does; this mode keeps Dolby's
  first frame without that silence. Where nothing is spliced its objects are
  those of `dolby` to the byte; at a splice they are those of `standard`
  over the window of the table above. It says `joc compat: dolby-unmuted
  (...)` on stderr, writes `policy` with its own name and rules into the loss
  report, and says that it changes nothing where it has nothing to act on, as
  `dolby` given does. It is an option, not the default.

  **The first frame held out (round 10).** The first-frame rule of `dolby`
  was examined a second time, on broadcast titles in no corpus, no earlier
  holdout and no earlier exam, against thresholds sealed before any of their
  objects was decoded: an object passes where its first-frame window is
  within six decibels of its own steady state (capped at 90 dB) or within
  one 24-bit LSB of Dolby's object sample for sample. Of 22 groups drawn with
  a fixed seed, 19 could be scored (two carry a clip gain in the cut, and
  Dolby's decoder stopped on one), with 153 objects: every one passes under
  `dolby`, at 101,5 dB at the median and 70,4 dB at the least, the largest
  difference 0,81 LSB; nine of them, quiet in the first frame, pass on the
  LSB and not on the ratio. Under `standard` all 153 fall short, by 42 to 74
  dB. `dolby-unmuted` scores the same, and is `dolby` to the byte in every
  cut: no cut holds a splice, so the exam does not tell the two apart. With
  the splice and gap rows of round 8 this is what made `dolby` the default
  (round 10, decided apart from the exam; `standard` has the rules of 0.12.0).
  `docs/audit/evidence/round-10-2026-12/i6-first-frame-exam.json`.
- **A payload that is not as long as it says** is not used, in an object
  output, in memory and in `verify` alike: its fields were read from the wrong
  bits, or the bits after them are not what they say. The matrices of the frame
  before hold in its place, as where a frame has no payload, and its sequence
  number is not read either. Up to 0.21.0 it was counted and used all the same.
  In twelve such payloads made in one scene the peak rose by up to 7.4 dB over
  the undamaged stream; held, it rises by 0.3 dB at most.
- **A payload that was changed and still reads** cannot be told where the
  checksum of its frame has been put right after it: what would tell it is the
  protection word of its container, and that word is not verified
  ([`eac3.md`](eac3.md#what-a-metadata-container-declares-and-the-joc-sequence-counter)).
- **The beginning of a stream.** The objects leave out the 256 samples of the
  core decoder's delay, and a channel decode of the same stream does not. The
  same moment is therefore 256 samples later in the channel decode.
  `--drop-decoder-delay` lines the two up
  ([`output.md`](output.md#where-an-e-ac-3-output-begins)).
- **The end of a stream.** The filter bank (577 samples) and the operator on
  the lowest subband (640) hold the objects back by 1,217 samples together,
  so the last 1,217 samples of the programme would come out of the subbands
  of a frame that does not exist. The objects are flushed with silence after
  the end, and so are as long as the core less those 256 samples. Dolby's decoder ends its objects
  that much earlier. Against the lossless source of one encode the flushed
  samples are 31 dB nearer than the silence of an output that is cut there;
  over about the last 130 samples, objects of low frequency content end up to
  22 dB louder than the decode of a stream that goes on. So the tail is kept,
  and the reports give its length as `flushed_tail_samples`
  ([`exit-codes.md`](exit-codes.md#the-state-of-a-delivery)): cut that much to
  have the samples that the stream alone decides. A render that ends in
  channels alone has no such tail, and its report no such field. With
  `--joc-low-fir` the length is that of the filter given, and the reports
  leave it out.
- **The LFE** is not part of JOC (table 47, note); it comes from the core
  decode and is aligned with the objects by delaying the objects' start by
  the filter bank delay.
- **Object order.** The OAMD program lists beds, then ISF, then dynamic
  objects; JOC objects fill that order minus the LFE. Complexity index 16
  in the streams measured means 15 JOC objects plus the LFE bed.
- **The Dolby decoder writes objects too**, which is what settled the two
  points above. Its GStreamer element `dlbac3dec` takes
  `out-ch-config=21` ("RAW"; Reference Player 3.2.0 does not list it, 4.3
  does) and then emits the coded objects as PCM instead
  of a channel bed, and `dlboar` renders them to up to 9.1.6.
  `docs/dolby-tools.md` has the pipeline; `docs/evidence/2026-09-09-c.md` has
  the measurements.

## Where the objects end

A frame without a JOC payload is one of two things. The payload was lost out
of a programme that goes on, and the matrices of the frame before are the best
guess at what it said. Or the objects end there, as where a 5.1 programme is
joined to an object programme, and the matrices of another programme say
nothing of what is heard. Round 19 separates the two, for `verify` and for
every object output by the same code.

**What decides is what the stream says.** A frame with JOC declares it in its
`addbsi` (TS 103 420 clause 8.3), under the checksum of the frame.

| A frame without a JOC payload | is taken as |
|---|---|
| whose checksum fails, or that does not decode | damage, told as such; the matrices hold |
| that still declares JOC | a lost payload (`joc.missing_payload`, or `emdf.missing_container` where the whole container is gone), however many there are in a row; the matrices hold |
| that no longer declares it, where the payload before it was declared | the end of the objects (`joc.program_change`), at that frame |
| without the dependent substream the payloads came in, where the independent one states another coding than beside them | the end of the objects, at that frame |
| the same, where the independent one states what it did | a lost substream, until 3 of them have come in a row; the 3rd ends the objects |
| that does not declare it, where the payloads never were declared | a lost payload, until 48 of them have come in a row; the 48th ends the objects |

How many payloads are missing is no measure of what happened. Over runs of 192
frames whose payloads were left out, at 30 places in 13 streams, 5 526 frames
in all, the objects with the matrices held were nearer to the undamaged ones
than the channels alone were in at least 96 of 100 frames at every distance.
The number 48 is where the worst tenth of the frames held falls off: its error
is -5 dB against the undamaged objects from frame 33 to 48, -3 dB from there to
64, and that of silence, 0 dB, from about 100 on. None of the 152 streams with
JOC counted above lacks a payload in a frame that declares it, and none has a
payload it does not declare.

In a 5.1.2 or 7.1 core the declaration is in the dependent substream, with the
payloads, and a 5.1 programme joined to one has no such substream to say
anything. What is left is the head of the independent frame: its syntax and
size, its channels, `dialnorm`, `bsmod`, its downmix levels, which optional
fields it has, and the JOC extension in its `addbsi`. In the 61 streams of this kind read for it
(64 of the 152 above are of it), none of these changes in any frame, so another
head is another programme. Damage that takes the dependent frames alone leaves
the head as it was. A programme joined with the very same head is told from
that only by staying: up to 2 frames of it are taken as damage. A dependent
frame that is there and fails its checksum is damage, as in the first row. An
independent frame that fails its checksum or does not decode states nothing:
what the last whole one stated holds, and the payload beside it is used.

A payload with a reserved `joc_ext_config_idx` is not used. Where it is the
first, the output is laid out for it all the same, and the next one is held to
that; a later one lays out nothing, and the matrices before it hold. Frames
ahead of the first that declares JOC are channels alone, and owe no container.

**What an output does there.**

| | The objects end | They begin again | The downmix configuration, the channels, the number of objects or the programme of the metadata change |
|---|---|---|---|
| `--format damf`, with `--metadata-only` too, and `adm` | ends, partial, exit 7 | -- | ends, partial, exit 7 |
| the same with `--on-layout-change split` | the set ends, whole | the next set begins | the set ends, whole, and the next begins |
| `--render` | goes on with the channels | goes on with the objects | ends, partial, exit 7 |
| a decode to samples | the channels, as ever | the same | the same |
| `verify` | `joc.program_change`, exit 7 | `joc.program_change`, exit 7 | `joc.program_change`, exit 7; where the programme of the metadata alone changes, `oamd.unusable`, exit 7 |

A file of objects has one programme, and its columns have no place for
channels, so it ends as it does at every change of layout
([`output.md`](output.md#when-output-files-open)), or, under
`--on-layout-change split`, goes on in another. No sample is written to a
column that is not its own.

A render has loudspeakers. In a part without objects each channel plays at the
place of its bed channel, at the level it is coded at and without a clip gain,
trims or bed distribution, the LFE among them: what the metadata of the objects
had made of the beds does not hold for it. A part of other channels than the
objects' core has, 7.1 for one, plays as its independent substream has it,
which carries the whole sound in 5.1; a run says so and exits 7. The channels
take the place of the objects over the 256 samples in which the core itself
goes from one programme to the other, the overlap of its transform, so there is
neither a hole nor a step, and nothing moves in time: past those samples the
part is the decode of the channels, sample for sample. A run says where each
part begins, and exits 0 where nothing else is wrong. A part whose independent
substream has a channel the core of the objects does not (one back surround,
say) ends the render as it ends a file of objects: partial, exit 7, with
nothing left out unsaid. A part of fewer channels than the core of the objects
has plays whole, and that they are others is no fault (from round 20; up to
0.22.0 the run exited 7 for it): 5.1, 5.0, 3.0 or 2.0 beside objects with a
5.1.2 or 7.1 core, and 5.0, 3.0 or 2.0, or any other of the channels of 5.1,
beside objects with a 5.1 core. The substream that carried the objects ends
there with all its frames given, and that is no fault of the render either,
however long the part is; one that stops and is flushed inside a part, of
objects or of channels alone, is one. A decode of the channels has one layout
and still exits 7 there. So does a render where the channels change inside such
a part, back to those the stream began with too: a programme with fewer channels
and one that lost a substream look the same there. Every such change counts
once.

Where the objects begin again, they take the place of the channels over the 256
samples from the first one their own metadata places them at, which is mostly
the first of the frame. Up to there the channels play, for as long as no
payload says where the objects are, with the clip gain of the payloads there,
which such a frame is coded under; it comes in over the first 256 samples, as
in every frame. Nothing is left of where the objects were before, or of their
gains, trims and bed distribution: the first place holds at once, as at the
beginning of a stream, but there is no ramp from silence as there, since the channels
have sounded up to it. The first JOC payload starts from its own first data
point, whatever `--joc-compat` says. Its counter is mostly 0, a splice. Where
objects follow objects Dolby's decoder is silent for 961 samples at one, and so
are they here by default; where objects follow channels it is not. In the one
stream this was compared on, its channels sound to the end, with no sample of
silence, and its objects follow at once from their own first data point.

**A stream that begins with channels alone** (round 20; the object outputs
refused it up to 0.22.0) has the outputs of one whose objects begin again:

| | The channels ahead of the first objects |
|---|---|
| `--render` | play, each at its own loudspeaker and from the first sample on; exit 0 where nothing else is wrong |
| `--format damf`, with `--metadata-only` too, and `adm` | are not written: their time is silent, the objects follow at their place in the stream, and the run says so and exits 7 |
| the same with `--on-layout-change split` | are in no set: the first begins with the objects, and says where that is; exit 0 where nothing else is wrong ([`streaming.md`](streaming.md#the-parts-of-an-e-ac-3-programme)) |
| a decode to samples | the channels, as ever |
| `verify` | `joc.program_change`, exit 7 |

The rule is that of the parts behind objects: a render has a place for channels
and plays them, a file of objects has none and does not pass one off for the
other. What is said above of the parts of a render holds for this one, the
channels that have no loudspeaker included; where those are the first of the
stream, there is no output and the exit code is 2. The core is decoded through
from one part to the next and never begins anew. So the first 1,215 samples of
the objects can hold what the filter banks had of the channels before them, and
from there on a set has those of their own frames alone, sample for sample where
the dither of the core is off (its sequence runs on from part to part). A
render has them once the objects have come in and reached their first place,
which takes a stream that begins with them a ramp from silence.

A render has to know the objects before it writes its first sample, and a file
in which none come is refused before anything is decoded. So a file that begins
with channels alone is read a second time, for its metadata alone and up to the
first objects, for a render and for a set alike; one that begins with objects is
read once. Of a stream read as it arrives, a render holds at most 64 MiB for it,
14 minutes at 640 kbit/s, and lets go of them as it plays them; one with more
channels ahead than that is refused (exit 2), and the same stream given by its
name is not. Of a track of a Matroska or MP4 file it is the bytes of the track
that count, not those of the file. A set of a stream read as it arrives is not held up: nothing is
read ahead of it and nothing held.

A file can change between the two readings. A render ends before first objects
that are others than those it was laid out for (another JOC layout, programme
or core): partial, exit 7. One that comes to its end without any objects says
so and exits 7.

A JOC payload that is not as long as it says is not used. Ahead of the first
that is, it is told (exit 7) and begins no objects, so that no output ends where
channels alone follow it.

A stream in which no objects come is refused (exit 2) as before: a file before
anything is decoded, and for a set a stream read as it arrives once it has
ended. An error of reading ahead of the first objects is told as one.

`--fill-missing` compares the groups on both sides of a gap and knows nothing of
the parts. Two things follow. Every group whose core has other channels than the
first group of the stream counts as one beside which the programme changes, so
no gap is filled in objects with a 5.1.2 core behind channels of 5.1, or in a
second set of another core; the gap is told, and why it was left. And where the
programme of the metadata changes over a gap while the JOC layout does not, the
silence goes to the set before it, and the next set begins behind it.

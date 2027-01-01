# Rendering to loudspeakers (`decode --render`)

`oadec decode IN --render LAYOUT -o OUT.wav` decodes the object programme of a
TrueHD Atmos or E-AC-3 JOC stream and renders it to a loudspeaker layout in
the same pass. Nothing of the object output is written to disk: the element
samples and the metadata events that `--format damf` would write go to the
renderer of the `oadec-render` crate instead, a block of 4096 frames at a time,
so memory does not grow with the length of the stream.

```text
oadec decode film.thd --render 7.1.4 -o film-714.wav
oadec decode film.ec3 --render 5.1   -o film-51.wav
oadec decode film.ec3 --render 2.0   --warp-mode lo-ro -o film-20.wav
oadec decode film.thd --render 5.1.4 --format pcm -o film-514.f32
oadec decode film.thd --render binaural --hrir sadie-d1-48k.wav -o film-hp.wav
```

**Status.** For TrueHD Atmos, 2.0, 7.1, 5.1.2, 7.1.2 and 5.1.4 are no longer
experimental after [the round 13 exam](#the-truehd-exam-of-round-13).
5.1 and 7.1.4 had already passed [the round 12 exam](#the-truehd-exam-of-round-12).
For E-AC-3 JOC, 7.1, 5.1.2, 7.1.2 and 5.1.4 are no longer experimental
after [the round 13 JOC exam](#the-e-ac-3-joc-exam-of-round-13). 2.0, 5.1 and
7.1.4 passed [the round 11 exam](#the-exam-of-round-11), taken with the top
loudspeakers' targets of 0.14.0, which have moved since. 9.1.6 is no longer
experimental for either codec after the exams of round 14, for
[TrueHD](#the-truehd-exam-of-round-14) and for
[E-AC-3 JOC](#the-e-ac-3-joc-exam-of-round-14). Binaural is no longer
experimental after [the round 18 exam](#the-binaural-exam-of-round-18): it is
a virtual 7.1.4 through the HRIR set that is given, and makes no claim to
sound like Dolby's headphone render. The exams of rounds 12 to 14 were taken
with the stream's own timing. A later exam of TrueHD 7.1.4 with that timing, on
[the sealed films of round 19](#the-sealed-films-of-round-19), did not pass. The default is `--render-timing player` since; it met the criteria
there, but was measured for information only. A measurement of `player` of its
own, with limits written first, [did not pass
either](#the-player-timing-on-whole-films-round-20): it was nearer to Dolby's
render than `stream` in every window where the two differ, but not everywhere
by as much as had been asked. What the renderer does
is taken from open documents, and, where Dolby's render was measured to differ
from their text, from that measurement: a stream's own trims, the bed
channels, the targets of the top loudspeakers, the surrounds of 5.1.2 and
5.1.4 under the warp mode `normal`, the surround fold of Lo/Ro and Pro Logic
IIx, and the trim of an object below ear level
([which part is from where](#what-the-renderer-does-and-from-which-document)).
How near it comes to Dolby's own object renderer is in [What was
measured](#what-was-measured), including where it is only approximate.

## The command

- **Input**: a TrueHD stream whose presentation 3 is an Atmos object
  programme, or an E-AC-3 stream with JOC objects. Anything else is refused
  before an output is opened (exit 2), with the reason the stream gave. A
  stream on standard input (`-`) is read once, as it arrives, as an object
  output reads it, and rendered as a file of it is (round 11; it was taken
  into memory whole before; `docs/streaming.md`).
- **Layouts**: `2.0`, `5.1`, `5.1.2`, `5.1.4`, `7.1`, `7.1.2`, `7.1.4`,
  `9.1.6`; and `binaural`, for headphones ([below](#binaural-headphones)).
- **Output**: 32-bit IEEE float samples, interleaved in the layout's channel
  order: a `WAVE_FORMAT_EXTENSIBLE` file with `--format wav` (the default,
  RF64 past 4 GiB), headerless little-endian samples with `--format pcm`, a
  CAF or Wave64 file with `--format caf` or `w64`. A float render is not
  clipped: a sample above full scale stays in the file, and the run says how
  many there were, their peak and the gain that would bring them under it. `--sample-format s24` or `s32` writes integers instead, by
  the rule of [`output.md`](output.md): a sample at +1.0 or above, or below
  -1.0, is clipped (-1.0 itself is the smallest integer, and kept), and the
  run counts what it clipped and says the gain that would have avoided it, on
  stderr, never silently; the exit code is not changed. `--json`, `--report`
  and `--events` say the same, in `clipped` or `above_full_scale`
  ([`streaming.md`](streaming.md)).
  `--split-mono` writes a mono file of each loudspeaker, named by it
  (`film.Ltf.wav`), with its own speaker bit (below).
- **Options that apply**: those of the object decode of the stream:
  `--fill-missing`; `--keep-duplicates`, `--on-error`, `--on-burst` and `--threads` for TrueHD
  (`--threads` is taken for E-AC-3 too, and changes nothing there); `--no-dither`, `--no-tpnp`,
  `--ecpl-spec`, `--aht-coupling-fill`, the JOC readings and `--joc-compat` for
  E-AC-3, and `--on-crc-error` too; `--warp-mode` for 5.1, 2.0, 5.1.2 and 5.1.4
  (below); `--render-timing`; and those of a sample file and its reports:
  `--sample-format`, `--split-mono`, `--bext` (with `--format wav`), `--json`,
  `--report` and `--events`. `-p` may be given only as 3.
- **Refused**: `--format damf` or `adm`, `-o -`, `-p all` and
  `--programme all`, the options of an object file (`--no-bed-conform`,
  `--all-events`, `--dolby-origin-tag`, `--loss-report`, `--isf`,
  `--adm-allow-non-profile-rate`, `--fps`, `--adm-interpolation`,
  `--trim-mode`), `--order`, `--warp-mode none` (which names no mode in an
  object file) and any `--warp-mode` of a layout other than these four, the
  reports and stream options of a decode of
  channels (`--pipeline-stats`, `--on-layout-change`, `--start`), `--drop-decoder-delay`, `--core-only`, `--decorrelate`, `--programme`, `--metadata-only` and `--joc-tap`.
- **Level**: the render applies no dialogue normalisation and no dynamic range
  control. Dolby's TrueHD object decode does apply the dialogue normalisation
  ([measured](dolby-tools.md#the-reference-player-also-decodes-to-objects)): on
  presentations of −27 and −28 dB it came out 4 and 3 dB lower than the coded
  samples, the distance of the stated value from −31 dB, and at −31 dB it
  changed nothing. The render here is louder than Dolby's by that amount, and
  says so for a TrueHD presentation that states another value than −31 dB: a
  `render:` line and `object_output.dialogue_level` in the report give the
  value and that it was not applied. Objects of
  E-AC-3 JOC streams of −26 and −27 dB had no such gain in the chain measured,
  with dynamic range control suppressed.
- **What it says**: the summary of the object decode, with the line of what
  was written beginning `render LAYOUT:`, and lines beginning `render:` for
  the warp mode a 5.1, 2.0, 5.1.2 or 5.1.4 followed, a WAVE mask that could not be written,
  the trims of the stream a layout does not apply ([Trims](#trims)),
  unapplied object fields and trim bypass requests, and bed
  distribution requests with unsupported routing or unmeasured bed sets,
  intermediate-spatial-format objects that were not rendered, events of
  elements the audio has no column of ([below](#where-a-render-stops)),
  events that arrived late and samples above full scale. What the stream said
  that the programme model does not carry (distance, divergence, a change of
  warp mode) is counted in the loss lines, under `render:`. None of it is a
  declared loss: a render does not exit 4 (`docs/exit-codes.md`). The warp
  mode is of the 5.1 and 2.0 downmixes and of the surrounds of 5.1.2 and
  5.1.4; any other layout, 7.1.4 and binaural among them, does not use it, so what the stream says of it, or a
  change of it, is no loss to it and is not counted. The trims of a stream
  are applied ([Trims](#trims)), so they are not counted as lost either.

The opening ramp applies per element, including beds and LFE, in both
TrueHD and JOC. A zero-duration update reaches its target immediately. An
inactive first update has a silent target. In binaural render the ramp
shapes the loudspeaker feeds before the headphone fold. A restart
within a render continues from the gains already in use. Where JOC objects
return after a part of channels alone, their first positions and gains apply
afresh, and nothing before that place goes by them; a render ends where the
object programme becomes another
([`joc.md`](joc.md#where-the-objects-end)).
The timing row below describes the library default, which applies the first
target at once.

### Where a render stops

- **A sample that is not a finite number**: the render stops there with an
  error (exit 2) rather than write it, and takes its files back as after a
  [failed write](output.md#when-writing-fails).
  No reading of the command line makes one; `--binaural-lfe` refuses a level
  whose gain no 32-bit float holds (above 770.6 dB).
- **TrueHD whose major sync and first Object Audio Metadata disagree**: the
  audio is laid out as the major sync says, an element a column, and the
  events find their element by id, as the DAMF writer writes them. Where the
  two agree column for column and the metadata has more elements at the end,
  the render goes on as DAMF and ADM do: the events of the elements beyond
  the audio are left out (they have no column), and the run says how many
  and of which ids. Where an element moves to another column (the major
  sync says no LFE and the metadata has one), an event would reach the audio
  of another element: the render is refused (exit 2), as DAMF and ADM
  refuse such a stream. Where the first payload comes in the first second,
  the refusal comes before anything is written; where it comes later, the
  refusal comes where the decode meets it, and the file begun is removed,
  or every mono file of `--split-mono` (`docs/oamd.md`). The events counted are those that
  reach an element, as DAMF and ADM count those they write.
- **E-AC-3 whose sampling frequency changes part way**: a render is of one
  rate (a WAVE header, the responses of a binaural set), so it ends at the
  first frame group of the new rate, in every layout, as a TrueHD decode ends
  at a configuration change: what came before is kept as partial output
  ([`output.md`](output.md)), the run says where it stopped, and it exits 7
  (a mid-stream configuration change).
- **E-AC-3 whose JOC objects become others part way** (another downmix
  configuration, other channels, another number of objects or another programme
  of the metadata): the render ends there in the same way, exit 7. Where the
  objects **end** and the channels go on alone, the render goes on with the
  channels, each at its own loudspeaker, and with the objects where they begin
  again ([`joc.md`](joc.md#where-the-objects-end)).

### Channel order and WAVE mask

The channels are in the bit order of the `WAVEFORMATEXTENSIBLE` channel mask,
with the top middle and wide pairs, which have no bit, last. The 5.1 surround
pair is written with the side bits, as oadec's TrueHD decode writes Ls and Rs.
The two top loudspeakers of 5.1.2 are a top middle pair, as ETSI TS 103 448
annex A and Dolby's consumer renderer have them, and have no bit.

| Layout | Channels | `dwChannelMask` |
|---|---|---|
| 2.0 | L R | `0x3` |
| 5.1 | L R C LFE Ls Rs | `0x60F` |
| 5.1.2 | L R C LFE Ls Rs Ltm Rtm | `0` (no bit for Ltm, Rtm) |
| 5.1.4 | L R C LFE Ls Rs Ltf Rtf Ltb Rtb | `0x2D60F` |
| 7.1 | L R C LFE Lrs Rrs Lss Rss | `0x63F` |
| 7.1.2 | L R C LFE Lrs Rrs Lss Rss Ltm Rtm | `0` (no bit for Ltm, Rtm) |
| 7.1.4 | L R C LFE Lrs Rrs Lss Rss Ltf Rtf Ltb Rtb | `0x2D63F` |
| 9.1.6 | L R C LFE Lrs Rrs Lss Rss Ltf Rtf Ltb Rtb Ltm Rtm Lw Rw | `0` (no bit for Ltm, Rtm, Lw, Rw) |

A mask of zero is the format's way of saying the assignment is not stated,
the rule `decode` follows for every WAVE file (`decode::wave_channel_mask`);
the run says so. A binaural render is `0x3`, the front pair. A CAF file
states the same mask as its channel bitmap, and a mask of zero as discrete
channels in order; a Wave64 file has the same `fmt ` as WAVE.

With `--split-mono` the file of each loudspeaker has the loudspeaker's own
bit, from the table above (`0x1000` for Ltf, `0x10` for Lrs), and the top
middle and wide loudspeakers, which have none, a mask of 0; so the files of
a render to 7.1.2 or 9.1.6 state every loudspeaker that has a bit, where the
file of every channel can state none. The run says which files have no bit.

These masks were checked against the WAVE speaker bits when the containers
of round 10 were added, and none was wrong: what changed is that the CAF,
Wave64 and mono files carry them too.

## What the renderer does, and from which document

| Part | Source |
|---|---|
| Loudspeaker positions of 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2, 7.1.4 (2.0 is folded from the 5.1) | the panner targets of ETSI TS 103 448 V1.1.1 annex A (tables A.3 to A.8), which are for the panner and are not where the loudspeakers stand: the top loudspeakers of 5.1.4 and 7.1.4 a quarter of the room in from the walls, the top middle pair of 5.1.2 and 7.1.2 a quarter in from the side walls, the surrounds of 5.1.2 and 5.1.4 at the sides, but for objects under the warp mode `normal`, which has them at the back ([below](#the-surrounds-of-512-and-514-round-12)). The quarter is measured Dolby behaviour; the text says otherwise: 15/62 and 47/62 of the room (x = ∓16/31, y = ±16/31), the points of the OAMD position code, where the tables print 0.25 and 0.75 ([below](#the-top-targets-round-12)). The 5.1 keeps ITU-R BS.2127-1's surrounds at the back and reaches annex A's for objects by the warp of its downmix (below), which puts the room's front half between the front row and the surrounds as annex A's targets do. Lo/Ro and Pro Logic IIx fold 7.1 instead (below) |
| 9.1.6, which neither BS.2051 nor annex A defines | the ear-level positions of ITU-R BS.2127-1 clause 11.2, with the wide pair where ETSI TS 103 420 table B.10 puts its bed channels. The top front and back targets match those of 7.1.4, and the top middle targets match those of 7.1.2, as measured on Dolby's renderer ([round 14](#the-916-targets-round-14)) |
| Objects | the Cartesian point source panner of ITU-R BS.2127-1 clause 7.3.10, which is the point source panner of TS 103 448 clause 5.2.2 (the same steps and tolerance), the object's gain and its trim applied |
| Trims | TS 103 448 clause 5.3, at the object position or the nominal position of a measured bed channel: the automatic trim of pseudocode 16 or the stream's own of pseudocode 17, with the surround trim giving way to the height trim away from ear level as measured ([Trims](#trims)) |
| Bed channels | The default renderer uses the nominal object positions of TS 103 420 table B.10 for routing and trim through 7.1.4, including virtual 7.1.4. Lo/Ro and Pro Logic IIx apply the object fold to these beds. Ordinary 9.1.6 routing uses BS.2127-1 clause 8 (DirectSpeakers), with configuration 8 trim at the nominal input positions. When requested by OAMD, measured beds use [bed distribution splits](#bed-channel-distribution). LFE channels go to the LFE without trim. [Bed channels](#bed-channels) gives the measured layouts and exceptions |
| Timing | BS.2127-1 clauses 6.4.1 and 7.2: an element is silent until its first event, which takes effect at once; a later event moves the gains linearly over its ramp (`ramp_duration`, TS 103 420 clause 5.3.2) |
| 5.1 | The `warp_mode` selects "Direct render" (`normal`), "Direct render with room balance" (`warping`: the object's position scaled as TS 103 420 table 32 gives it), or a surround fold from 7.1 ("Lo/Ro" or "Dolby Pro Logic IIx"). |
| 2.0 | the guide's Lo/Ro of that 5.1 (clause 11.2): Lo = L + C·(−3 dB) + Ls·(−3 dB), the same on the right, the LFE dropped |
| Ear level of 5.1.2 and 5.1.4 | `normal` pans objects with the surrounds at the back. `warping` places the surrounds at the sides. Lo/Ro and Pro Logic IIx fold the surrounds from 7.1.2 or 7.1.4, passing the front and height channels through ([below](#the-surrounds-of-512-and-514-round-12)). |

### Render timing

`--render-timing player` is the default since round 19
([why](#the-sealed-films-of-round-19)); before, `stream` was, and the TrueHD
exams of rounds 12 to 14 were taken with the stream's positions, before there
was an option. A batch can pass the same timing option to its TrueHD and
E-AC-3 JOC renders. JOC uses stream timing with either setting.
`--render-timing` requires `--render`.

With `--render-timing stream` TrueHD uses the exact sample positions and ramp
lengths from the stream, on its PCM clock. Trims and bed distribution changes
use the exact payload sample. Each element still ramps in from silence on its
first target. This is the timing of oadec 0.21.0, and the output of an undamaged
stream is byte for byte that of 0.21.0 without the option; the muting of a
[burst after a loss](truehd.md#after-a-loss) applies with either timing.

`--render-timing player` reproduces the timing measured on Dolby Reference
Player at its default 32-sample processing block size. The 32 samples are a
setting of that player and not a value the stream carries. The grid begins at
the first sample of the decode. To compare the render of a cut with the render
of the whole stream, begin the cut a multiple of 160 samples into it, which is
4 access units at 48 kHz and 2 at 96 kHz: elsewhere the cut has another grid. For TrueHD it rounds
the access unit start down to a multiple of 32 PCM
samples and adds the rounded offset within that unit. The offset and ramp
length round to the nearest multiple of 32, with ties rounded down, after
conversion to the PCM sample rate. Trims and the bed distribution flag
start on the same grid, using the payload offset. A later update replaces
pending updates for its element at or after its effective sample. DAMF,
ADM and event dumps retain the original timestamps and durations.

In `player` mode, at 48 kHz let the AU length on this clock be 40 samples
and the extra delay be 32. At 96 kHz these are 80 and 64 samples. If the
AU start plus that length is off the 32-sample grid, the first block starts
at its grid sample. If its rounded ramp is longer than the extra delay,
it ramps again at that delay from the gains it has reached, over the full
rounded length. Later blocks of the payload start once, at their grid
sample plus the delay. If the AU end is on the grid, the delay is zero. The
later-block delay was measured at 96 kHz, and in round 19 at 48 kHz too: of
40 later blocks of synthetic payloads there, 30 started 32 samples after
their grid sample and the 10 whose AU ends on the grid without a delay.
A superseding update can replace a restart that is still pending. An
explicitly timed repetition can retarget a ramp still in progress. The clock
includes samples of concealed gaps.

An untimed restatement of the target during an active ramp (every offset and
the duration zero) differs, as measured in round 19 on synthetic streams at
48 and 96 kHz: Dolby's renderer cuts the ramp there and is at the target at
once, and `player` lets the ramp run on, for 8 to 8.7 ms more in the streams
measured. None of 39 real TrueHD streams searched has one, and oadec does
not copy the cut.

When a payload is scheduled before a previous payload's still-pending
settings, those settings move to the new payload's sample. Settings at
the same sample are applied in arrival order, so the latest distribution
flag and latest supplied trims hold. This ordering was outside the
player measurements.

With a 40-sample processing block, asked for explicitly, the measured render
component used a 40-sample grid and a single ramp start, at 96 kHz and, since
round 19, at 48 kHz (60 of 60 blocks). Without the setting it used 32 samples
at both rates. The `player` mode represents the default configuration.
Other devices were outside the measurements. The 44.1 and 88.2 kHz families
follow the corresponding 48 and 96 kHz sample counts by inference. At 176.4
and 192 kHz, `player` uses only the 32-sample grid.

The timing was put to an exam sealed before Dolby's render was seen: 18
synthetic streams of six moving objects at 48 and 96 kHz, 66 renders of 2.0
to 9.1.6, every loudspeaker's error at most -60 dB of its signal and every
window of 1024 samples within 0.01 dB. **It did not pass whole**: 57 renders
met it, among them all 36 at 48 kHz, and 9 at 96 kHz did not.

- Eight are one 96 kHz stream, in every layout. The player did not apply its
  first payload and stayed silent until the second. oadec plays the objects
  from the first. After the second, the 9.1.6 render agrees to -84.6 dB. Six
  more player runs, after the exam, gave the same bytes again and the same
  loss in access unit 1 and 3, with or without a payload before it. In each
  case the payload's grid sample is before the start of its access unit.
  Such payloads later in those streams were applied, and so were those tried
  at 48 kHz then. In round 19 other synthetic streams showed the loss later
  in a stream too, and at both rates: of 140 moves, 5 were lost at 48 kHz
  (and 10 began 32 samples late) and 12 at 96 kHz. It depends on how the
  audio is handed to the renderer: the 12 were back once the 96 kHz audio
  came in buffers of 40 samples instead of 80. In 15 real 48 kHz clips whose
  first payloads are timed alike, the estimated effect is at most -125 dBFS.
  oadec does not copy the loss.
- One is a 9.1.6 render with a single window 0.0105 dB off, at -53 dBFS. Its
  error over the whole file is below -75 dB of every loudspeaker judged.

The player goes silent when a 48 kHz stream stops carrying payloads: the
sound is cut abruptly about 10,240 samples (213 ms) after the last one, give
or take a block. The widest gap between payloads seen in real streams is
106.7 ms, so this does not touch them. oadec does not copy the cut: it keeps
the last state, with either timing.

On the same 18 streams `stream` was nearer to the player than oadec 0.17.0
on every one, compared in 9.1.6. Two streams made with Dolby's encoder, each as TrueHD
and as E-AC-3 JOC, passed a second sealed exam on 5.1, 7.1.4 and 9.1.6. The
error of the TrueHD renders is -69 to -86 dB with `player`, -42 to -47 dB
with `stream` and about -28 dB with oadec 0.17.0. The first ramp of the JOC
renders is within -58 dB, against -6 dB before.

#### The sealed films of round 19

Eight TrueHD Atmos films not seen before were rendered to 7.1.4 by oadec
0.21.0 and by Dolby's renderer: 120 s of seven of them and the whole of the
eighth. The criteria were sealed first, for the default of that version,
`stream`: every window of 5 s in which both sides sound at or above 25 dB of
signal to error on every loudspeaker, nine in ten of them higher still (30 dB
on the worst loudspeaker, 35 dB on the others), an error at or below
-100 dBFS always good enough, the same alignment and gain. **The exam did not
pass**: seven films met every criterion, and the film measured from end to
end did not. 1598 of its 1608 windows met the window criterion and six were
below 25 dB; the largest error on a loudspeaker in any window was -68.4 dBFS.

`player` was measured in the same run for information only and had no part in
the verdict. With it every window of all eight films was within the criteria,
and the largest error was -102.5 dBFS. That is why it became the default; it
was not the subject of the exam, and the exam stays failed.

Three films, the whole one among them, were decoded and rendered by the
Reference Player. For the other five, objects and metadata taken from the
stream by oadec were fed straight to the same Dolby renderer, so they test the
render and not the decode. The 32-sample block is that player's default; no
other device was measured.

#### The `player` timing on whole films (round 20)

`player` was then measured by itself, against Dolby Reference Player 4.3 in
7.1.4, on whole films. The films, the number of runs and the limits were
written down and sealed first. The films had been used in round 19, so this is
a measurement and not an exam on unseen material. Beside the criteria of round
19 it asked, in windows of 5 s, for

- an error of at most -90 dBFS on every loudspeaker in every window, and below
  -96 dBFS in 99 % of them;
- in at least 95 % of the windows where the renders with `player` and with
  `stream` differ by more than -100 dBFS, an error at least 12 dB smaller with
  `player` than with `stream`;
- at least three films that meet everything and have 30 such windows or more.

**It did not pass.** Five films were given to the player. It refused two of
them. The other three:

| Film | Windows measured | Largest error, `player` | Largest error, `stream` | Windows where the two differ | Of these, at least 12 dB nearer | Verdict |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| 1 | 1245 | -103.9 dBFS | -77.8 dBFS | 6 | 6 | undecided: too few such windows |
| 2 | 1115 | -99.7 dBFS | -83.7 dBFS | 54 | 44 (81 %) | not passed |
| 3 | 1541 | -100.2 dBFS | -73.2 dBFS | 193 | 183 (94.8 %) | not passed |

`player` met every other criterion on all three. In the windows that missed
the 12 dB it was still the nearer of the two, by 5 to 12 dB. What is left of
the error there is about -100 dBFS, and where it comes from is not known.
`player` stays the default. The limit was not changed after the result.

#### The position steps and the trim of `player`

In a TrueHD render to 7.1.2, 5.1.4 or 5.1.2 at 48 kHz with `player` timing, the
position of an object and the targets of the loudspeakers go to the nearest
1/32768 of the room before the panner, half a step up. On each axis, counted
from the left wall, the front wall and ear level, the right and the back wall
are at 32767/32768 and the ceiling is at 1. The gains between the steps follow
the same law as elsewhere.

The automatic trim is worked out at the position on the steps too, with one
difference: the ceiling counts as 32767/32768 to the trim, while the panner has
it at 1. An object at the ceiling of the front wall is so 1/(0.8 x 32768) short
of the whole trim.

The trim *d*, in dB, becomes a factor by a cubic in place of the power of ten.
With w = 1 + d/(20 log10 2) the factor is 2^w/2, and 2^w between 0 and 1 is
1 + aw + bw^2 + cw^3, with a, b and c 11244, 4175 and 965 of 1/16384. The three
numbers were first read from the reference renderer's output: a cubic fitted to
its trim factors has them to within 0.05 of 1/16384. The four conditions were
found afterwards and give the same numbers. They are that the cubic is 1, the
square root of 2 and 2 at w = 0, 1/2 and 1, and that its slope at 1 is twice
that at 0, so that it goes on into the next octave without a kink. Then
a = 12 - 8 sqrt 2, b = 3 - 4a and c = 3a - 2, each to the nearest 1/16384.
The factor is at most 0.006 dB from the power of ten for these trims.

In 5.1.4 and 5.1.2 an object at ear level reaches the side pair where twice its
way from the front is 32767/32768, half a step before the middle of the room.
The top layer and 7.1.2 have no such difference.

The steps are used only where they were measured: an active object at 0 dB
with no size, zone limit, snap, trim bypass or screen reference, elevation
allowed, at or above ear level, at a position without extended precision, while
the programme leaves the trims automatic and the warp mode is `warping`, as it
is for a stream that names none. The streams measured named none; one that names
`warping` is taken as the same. In 5.1.4 and 5.1.2 that is the warp mode of the
render ([Warp mode](#warp-mode)). 7.1.2 has none, as it pans alike in every
mode; there it is the mode the stream's metadata names at the time, and while
that is `normal`, `pro-logic-iix` or `lo-ro` no object is on the steps. Any
other object, every bed channel, E-AC-3 JOC, `stream`, `binaural`, the other
layouts and the other sample rates are rendered from the exact positions. An
object that changes from one to the other ramps from the gains it has.

Three fields do not take an object off the steps, though they were not measured
with them: its distance and its divergence, which no render here applies, and
the reserved `global_trim_mode` 3, which is read as automatic trims.

The reference renderer's output agrees with this: over 308 positions of a point
object at rest the largest error of this program on a loudspeaker is -163.3 dBFS
in 7.1.2, -161.8 dBFS in 5.1.4 and -160.3 dBFS in 5.1.2, where it was -87.0 to
-88.8 dBFS. The positions, the rule and the limits were sealed before that
render was opened, and the rule passed. It was the second exam: a first one,
with the trim's ceiling at 1, did not pass, and that ceiling is the one change
made before the second, which had new positions. No exam was sealed for moving
objects. Over the 2242 ramps of the two exam streams, measured afterwards, the
largest error went from -87 to -90 dBFS to about -112 dBFS in each layout and no
ramp became worse; film content was not compared in these layouts. A ramp goes
to the new gains with the timing described above.

### Warp mode

The warp mode of 5.1, 2.0, 5.1.2 and 5.1.4 is the stream's: that of its first
Object Audio Metadata payload (of a TrueHD stream, the first usable one whose
elements fit their sizes). A stream that declares none is read as warping, as
Dolby's encoders read a DAMF set that names none (`docs/dolby-tools.md`), and
the run says so. It holds for the whole output: where objects begin again
behind channels alone and ask for another mode, or for none, the loss lines
count it. `--warp-mode` chooses another. The other layouts are panned the same
whatever the mode and take no `--warp-mode`; only the position steps of
`player` in 7.1.2 look at the mode the stream names
([above](#the-position-steps-and-the-trim-of-player)). Warping here is the
fixed scaling TS 103 420 publishes for the warp mode, the same for every
object; there is no screen-related warping and no adaptive warping.

| Metadata | Render behavior |
| --- | --- |
| Position, gain, warp and layout trims | Applied as described above and in [Trims](#trims). |
| Bed channel distribution | Measured rows apply where the layout, warp and bed support them. Ordinary routing is reported separately for unsupported layout and warp combinations and for unmeasured bed instances. Requests at or beyond the end of the audio, and combinations measured to produce ordinary routing, are quiet. |
| Object size, zone constraints, snap and screen factor | Each effective field is reported once. Objects use point panning at their room positions. |
| Disabled object elevation | Reported once for a position above ear level on a layout with height channels. The object's coded height is used. |
| Per-element trim bypass | Reported once when an object or a bed channel requests bypass and its position takes a non-unity trim. |
| Divergence and intermediate spatial format | Divergence is reported in the loss ledger. ISF objects are silent and counted; the matrices published for AC-4 are not applied (`docs/oamd.md`, *Intermediate spatial format*). |

The object notices follow active, unmuted targets before the end of the
render, including targets subsequently replaced at the same sample.
The same loss kinds appear in stderr and in `object_output.losses` with
`--json` or `--report`. When present, `trim-bypass-dropped` and
`screen-reference-dropped` have a count of 1 in a render report.

Where the documents leave a choice, a measurement chose between documented
readings. Where Dolby's render was measured to differ from the text, the
measured rule is used and said to be one: the top targets and the surrounds
of 5.1.2 and 5.1.4 under `normal` (round 12, below), the trims and the beds.
The figures taken from Dolby's output are the top targets (a single
coefficient fitted to renders kept from round 11, written as the point of
the OAMD position code it fell on, and then confirmed on new material), the
trim factor of `player`, the gains of a distributed bed and the surround
shares of Pro Logic IIx; the section of each says how it was read.

### Trims

A layout with fewer loudspeakers than the programme was mixed for plays the
objects behind the front and above ear level quieter: the trim of ETSI
TS 103 448 V1.1.1 clause 5.3. In its coordinates (X 0 at the left wall to 1
at the right, Y 0 at the front wall to 1 at the back, Z 0 at ear level and
1 at the ceiling; the object's position clipped to the room, and an object
below ear level taken as at ear level, by the panner and by the trim):

- **Automatic trim** (pseudocode 16), what a stream asks for unless it says
  otherwise: `max_trim · min(1, gY + gZ)` dB, with gY = min(1, Y/0.6) and
  gZ = clamp((Z − 0.2)/0.8), so the whole of it from Y = 0.6 back or at the
  ceiling; X plays no part. `max_trim = min(0, −4.5 + 3·min(1, mid/4) + 1.5·min(1, top/4))`
  from the layout's middle (ear-level, behind the front wall) and top
  loudspeakers, as table A.1 counts them.
- **The stream's own trims** (pseudocode 17), when its trim element says so
  (`global_trim_mode` 2 of ETSI TS 103 420 clause 5.5.12): for the layout's
  trim configuration, its surround trim tY, in full from Y = 0.5 back and
  linearly in front of it, and its height trim h, as
  `tY·(1 − Z) + h·Z` dB, and on a 2.0 of its own (configuration 0) its
  centre trim near the front centre. A configuration marked default takes
  the automatic trim, one marked disabled none, and a value it does not give
  is 0 dB. `global_trim_mode` 1 turns every trim off.
- **Above ear level, measured Dolby behaviour; the text says
  otherwise.** Pseudocode 17 adds the two, `tY + h·|Z|`, so that an object
  at the ceiling at the back takes both in full. Dolby's render lets the
  surround trim give way to the height trim linearly in Z, and at the
  ceiling applies the height trim alone. It was measured to: two sets of
  trims (surround −4.5 dB and height −7.5 dB; surround −7.5 dB and height
  −1.5 dB) at 38 points of the room each, on 5.1, 7.1, 5.1.2, 7.1.2, 5.1.4
  and 7.1.4, every point within 0.006 dB of `tY·(1 − Z) + h·Z` on every
  layout, where the text's sum was up to 7.5 dB away; the rule was written
  down and sealed before that measurement, after an earlier one had found
  it (below).
- **Below ear level, measured Dolby behaviour; the text says otherwise.**
  The text takes |Z|, so that an object at the floor has the whole height
  trim. Dolby's render trims it as if it were at ear level. Found in one
  exam of round 16 and put to a second, sealed one: four TrueHD streams, one
  of each warp mode, with 160 positions below ear level on eight layouts
  from 2.0 to 9.1.6. **That exam did not pass**: 113 of its 39,168 checks
  missed the limit, 112 of them levels, which may be 0.01 dB off and were at
  most 0.0148 dB off. The misses are all in small shares of an object, more
  than 10 dB below its loudest loudspeaker, and are as frequent for objects
  above ear level. Worked out afterwards from the same renders, Dolby's trim
  below ear level is within 0.002 dB of the trim at ear level; |Z| would be
  up to 14.7 dB away. The centre trim of a 2.0 of its own follows by the same
  reading and was not measured, nor were E-AC-3 JOC and a position that
  crosses ear level within a ramp.
- **When.** A trim element holds until the next one. Its trims reach every
  object and each bed channel with a trim position at the first sample of
  the payload. An element without an event there moves to its new level
  over the ramp its metadata gives.

| Layout | Middle, top | Trim configuration | Largest automatic trim |
|---|---|---|---|
| 2.0 (the Lo/Ro of the 5.1) | as 5.1 | 1 | −3 dB |
| 5.1 | 2, 0 | 1 | −3 dB |
| 7.1 | 4, 0 | 2 | −1.5 dB |
| 5.1.2 | 2, 2 | 4 | −2.25 dB |
| 7.1.2 | 4, 2 | 5 | −0.75 dB |
| 5.1.4 | 2, 4 | 7 | −1.5 dB |
| 7.1.4 (and the virtual 7.1.4 of binaural), 9.1.6 | 4 or more, more than 2 | 8 | none: the stream's own trims of configuration 8 alone |

- **Which configuration.** The trim configuration of a layout is table 7 of
  TS 103 448 (the row of its middle loudspeakers, the column of its top
  ones). No document says which layout each of the nine configurations a
  stream carries is for; TS 103 448 table 2 takes the trim fields as arrays
  of nine from the bitstream and pseudocode 17 indexes them by table 7's
  configuration, so the stream's configuration k is table 7's k. Dolby's
  encoder was measured to write the nine trim settings of a master in that
  order, which is also the order oadec's DAMF output names them in. 9.1.6 is
  not in table A.1; its counts put it in configuration 8.
- **2.0** is the Lo/Ro of the 5.1, as the Dolby Atmos Renderer user's guide
  (v5.5, clauses 11.1 and 11.2) makes normal stereo: it takes the 5.1's trim,
  not the −4.5 dB of a direct stereo render, and the stream's stereo
  configuration (0, with its centre trim) is not used.
- **Bed channels take trim at their nominal input positions** on the
  [measured routes](#bed-channels). In 9.1.6, configuration 8 applies to
  ordinary speaker routes and to each share of a distributed row. The
  automatic trim has unity gain in 9.1.6. LFE routes and bed routes that
  use table 6 stay at their untrimmed levels.
- **What is not applied**: the balance fields of a trim configuration (TS
  103 448 has no rule for them), and an object or bed channel's own
  `b_disable_trim`. The run says how many changes of
  the stream's trims carried a balance of the layout's configuration, and,
  on the 2.0 of a downmix, a stereo configuration not left to the automatic
  trim. It also reports a bypass where the element takes a trim.
- **Measured** against Dolby: automatic trim on 2.0, 5.1, 7.1, 5.1.2,
  7.1.2, 5.1.4 and 7.1.4, for objects and bed channels. The stream's own
  trims were measured on objects in configurations 1, 2, 4, 5, 7 and 8.
  Bed measurements cover 2.0 and 5.1 (configuration 1), and in round 15
  also 7.1, 7.1.2, 5.1.4, 7.1.4 and 9.1.6. For 5.1.2 and binaural the
  rule for the stream's own trims follows from the object measurements.
  The centre trim and the timing of a change follow from the text.
- **Dolby's encoder carried positions at the base resolution of the OAMD
  position code** (x and y in 62nds of the room, z in 15ths), without its
  extension bits (0.25 became 0.2667,
  0.75 became 0.7333, and 0.5 went back and forth between 0.4667 and 0.5333
  from frame to frame). The trim is of the position the stream carries.

### Bed channels

On the layouts of TS 103 448 table A.1 (2.0, 5.1, 7.1, 5.1.2, 7.1.2, 5.1.4,
7.1.4, and the virtual 7.1.4 of binaural), the bed channels L, R, C, Ls, Rs,
Lb, Rb, Tfl, Tfr, Tbl and Tbr are each rendered as an object at the nominal
position TS 103 420 table B.10 gives the channel, by the same panner, and
trimmed as an object there. On 5.1 and 2.0 that object goes through the 5.1
of room balance (`warping`) under the direct render modes. The stereo
output is folded from 5.1. Under Lo/Ro and Pro Logic IIx, bed objects share the same
surround fold and output trim as other objects. This routing
is **measured Dolby behaviour; the text says
otherwise**: TS 103 448 clause 5.2.5 routes a bed channel by its table 6,
which puts the top front channel of a 5.1 into its surround at −3 dB and the
side channel of a 7.1.2 on its side surround untrimmed, and clause 5.3.2
leaves a bed channel untrimmed. Dolby's consumer renderer, given beds that
its encoder carried as beds:

- put each of those channels on the loudspeaker an object at its position
  reaches (the top front of 5.1 and 7.1 on the front left, the top back of
  7.1 on the back surround, the side of a 5.1 whose warp mode was normal
  whole on the surround), and trimmed it by the automatic trim of that
  position (on 5.1: the side −2.5 dB, the back and the top −3.0 dB) and by
  the stream's own trims of configuration 1 (surround −9 dB and height
  −12 dB, then surround −6 dB and height −9 dB) on 5.1 and 2.0;
- did so on all seven layouts: every share within 0.006 dB of this rule,
  measured on a second master with other trims after the rule had been
  written down and sealed (the first measurement found it, with table 6
  up to 6 dB away on 2.0 and on 7.1.4 the same as table 6, which puts each
  channel on its own loudspeaker there).

Lw, Rw, Tsl and Tsr also use their nominal object positions and trims.
On 5.1, 5.1.2 and 5.1.4 the effective warp mode selects the panner for
these four channels. Normal mode uses the surround pair at the back.
Warping uses room balance, which has the surround pair at the side. Lo/Ro
and Pro Logic IIx fold the 7.1, 7.1.2 or 7.1.4 render of these channels,
using the output layout's trim. On 7.1, 7.1.2 and 7.1.4 (including the virtual 7.1.4 of binaural),
their position and trim follow the same rule in each of those modes.
The 2.0 downmix uses the Lo/Ro of its 5.1. The routing and trims of these
four channels passed an exam sealed before Dolby's render was seen, on 2.0
to 7.1.4 and 9.1.6: 19 TrueHD streams of the four warp modes, with
automatic trims, none and the stream's own, every share within 0.006 dB.
Its Lo/Ro and Pro Logic IIx streams still agree with the fold of round 16.
The ordinary 9.1.6 bed routing uses BS.2127-1 clause 8 at the positions of
TS 103 420 annex B. In the default mode, each non-LFE bed channel uses the
stream's configuration 8 trim at its nominal position. LFE channels go to
the LFE at unity.
The renderer uses the stream's warp mode unless `--warp-mode` overrides it.

#### Bed channel distribution

The OAMD `b_bed_chan_distribute` flag enables measured speaker splits for
specific input beds. In 9.1.6 these are the side surrounds of 5.1, 5.1.2,
5.1.4, 5.1 with wides, 7.0, and 7.1 through 7.1.6. The 7.0 and 7.1 beds
use the same split. They also include the front
and rear height pairs of 5.1.4 and 7.1.4, and the middle height pair of
5.1.2, 7.1.2 or a bed of just that pair. The front and rear heights share
with the middle speaker on their side. The lone middle pair and the
middle pairs of the `.2` beds share with both heights on their side.
In 7.1, 7.1.2 and 7.1.4 (including the virtual 7.1.4 of binaural), only the
side surrounds of the measured beds without a back pair split, between
the side and rear surrounds. Lo/Ro and Pro Logic IIx fold these measured
rows for 2.0, 5.1, 5.1.2 and 5.1.4. With `normal` and `warping`, the flag
has no effect on those four layouts.

The gains are rounded steady-state input/output measurements from synthetic
PCM probes, E-AC-3 JOC and synthetic TrueHD. Each split uses the automatic,
flat or stream-supplied trim at the input channel's nominal position.
All shares of a row receive the same trim, including a share sent to a wide
speaker. Bed instances are matched by their own channel sets. If a bed has
an unmeasured set on a layout that uses the flag, the render reports it and
uses the ordinary routing. LFE-only beds use ordinary routing without a note.

Round 15 exam A measured TrueHD 5.1, 5.1.2, 5.1.4, 5.1 with wides
and 7.1 beds in 7.1, 7.1.2 and 7.1.4, including a 5.1 bed with
stream-supplied trims. The 9.1.6 measurements additionally covered
2.0, 7.0, 7.1.2 and 7.1.4 beds, with stream-supplied trims on the
5.1, 7.1.2 and 7.1.4 beds. The side share sent to a wide speaker
retained the full side trim. A second sealed exam, on eight new streams with
7.0, 7.1, 7.1.2, 7.1.4, 7.1.6 and 5.1 with wides beds and other trims, passed
on 7.1.4 and 9.1.6 within 0.006 dB. A separate 5.1 bed exercised 2.0 and the
5.1 layouts. The trim-code test also measured a 5.1.4 bed with
stream-supplied trims on 5.1, 5.1.4, 7.1 and 7.1.4.

The flag takes effect at its payload's first sample, even when the payload
carries no trim element. An initial bed target starts with its selected row.
A playing bed moves from its current gains when the flag changes, using a
gain ramp of at least 64 samples. This transition length is a renderer choice.
`--no-bed-conform` is an object export option. `--start` and
`--on-layout-change` are not options of a render. The render uses the
time-stamped OAMD flag directly.

### Other presentations of the same stream

- **TrueHD's own 2.0, 5.1 and 7.1.** A TrueHD Atmos stream carries channel
  presentations beside its objects, made by the encoder. They are not
  `--render 5.1` or `--render 2.0`, which render the objects. In 72 of the 103
  Atmos tracks of one library the 7.1 is a downmix of the objects, the 5.1 one of
  that 7.1 and the 2.0 one of that 5.1. In 28 the stream codes the 5.1 apart (in
  one of them the 2.0 too), so it need not be a fold of the 7.1: it can be another
  mix, or lie some samples off it. In the other 3 the 7.1 is coded apart from the
  objects, and the 5.1 and 2.0 are still folds of it. `-p 0`,
  `-p 1` and `-p 2` decode those presentations as they are, to the bit.
- **E-AC-3 JOC.** `--render 2.0` renders the objects. A player can make its
  2.0 from the coded 5.1 core of the stream instead, by its own downmix, and
  that 2.0 can differ from this one; we infer that Dolby's Reference Player
  application does so, which would explain the differences of up to 2.8 dB
  its 2.0 showed against this render, but that path was not measured. On the
  object path of Dolby's tools the surrounds were measured in phase with the
  fronts (0.000°, no 90° shift), and their 2.0 was the in-phase Lo/Ro of
  their own 5.1, as here.

`oadec-render` also has readings that are not the default, kept for
measurement and not reachable from the command line: 5.1 and 2.0 panned
directly to their own loudspeakers (BS.2127-1; the 2.0 then takes the
stereo configuration's trims), every bed channel by TS 103 448 table 6 and
untrimmed as the text says (the default of oadec 0.13.0), bed channels by
BS.2127-1 clause 8 at the positions of TS 103 420 annex B or by its mapping
rules of table 16, and a ramp that moves the position instead of the gains.

### The arithmetic

The renderer takes the 24-bit samples of the objects in 32-bit float, which
holds every one of them exactly, and works out the gains in 64-bit float. The
gains are rounded to 32 bits, and the ramps, the products and the sums are
made in 32 bits. How far that may take a feed from the same render in 64 bits
follows from the operations. With u = 2⁻²⁴ and γ(n) = n·u / (1 − n·u):

- a sum of n elements is within γ(n)·Σ\|g·x\| of the sum of the same gains g
  and samples x in 64 bits;
- a gain at rest is within u of itself, and a gain in a ramp within γ(6) of
  the largest gain of the ramp; a ramp that cuts k others short, one inside
  the other, stays within γ(6(k + 1)) of the largest gain of them all;
- a feed is within the first bound and the sum of \|x\| times the second of
  the feed in 64 bits.

`crates/oadec-render/tests/numeric_bounds.rs` holds every sample to these on
every layout, for one object and for sixteen, at full scale, at −40 and at
−100 dBFS. In those renders the error of the sum is 142 to 152 dB under the
feed, and that of the gains 147 to 150 dB. For one object at full scale both
are 15 dB and more below the rounding of a 24-bit sample (−149.3 dBFS); for
sixteen at once, all at full scale, the sum's is between 4 dB below it and
3 dB above it. These figures were measured on x86-64 Windows. They are not
limits; the limits are those above.

## Binaural (headphones)

`--render binaural --hrir SET.wav` renders the programme to a virtual 7.1.4
and folds each of its loudspeakers to the two ears through the head-related
impulse responses (HRIRs) of its direction: the virtual loudspeaker method of
the classic literature, with the responses of a measured set. The file is two
channels, left and right, of 32-bit float (the WAVE mask of the front pair),
as long as the 7.1.4 render of the same stream; what a response rings on
after the last sample is not written.

| Part | What it does, and from where |
|---|---|
| Virtual layout | 7.1.4, rendered as `--render 7.1.4` renders it, the loudspeakers at the nominal directions of ITU-R BS.2051-3 system J (4+7+0): L/R ±30°, C 0°, Lss/Rss ±90°, Lrs/Rrs ±135° at ear level; Ltf/Rtf ±45° and Ltb/Rtb ±135° at 30° up |
| Responses | each loudspeaker takes the left and right response of the measured direction of the set nearest to its own (the smallest angle; of those within 10⁻⁹ degrees of the smallest, which is the rounding of the arithmetic, the first of the set; distance plays no part). There is no interpolation between directions. The run says, for each loudspeaker, the direction it took and how many degrees off it is, and warns of those more than 15 degrees off ([below](#a-set-with-few-directions)) |
| Convolution | overlap-save in the frequency domain, in double precision: a response of up to 1024 taps in one partition (transforms of four times its length rounded up to a power of two), a longer one in uniform partitions of 1024 (Wefers, *Partitioned convolution algorithms for real-time auralization*, 2015). No latency is added: each output sample is the causal convolution of the input up to it |
| LFE | no HRIR: added to both ears at +5.5 dB, the level the Dolby Atmos Renderer user's guide v5.5 gives its binaural headphone output (clause 9.1, p. 48; clause 23.2, p. 200: "LFE signal is added to the binaural headphone output at +5.5 dB"). `--binaural-lfe DB` gives another level, `--binaural-lfe off` leaves it out. The bass can be stronger than in the 2.0 render, which leaves the LFE out |
| Level | nothing is limited or clipped: the float file keeps every sample, the run counts those above full scale and gives the peak of the two ears. Peaks above full scale are common ([below](#the-binaural-exam-of-round-18)): keep the float file, or lower its level before it is made integer |
| Sample rate | the set's must be the stream's; nothing is resampled, and a set at another rate is refused before the output is opened |

What it does not do: there are no distance modes (near, mid, far), no room,
reflections or reverberation, nothing that changes with the programme's
metadata, and no remapping to a screen. The render is the same for every
object at a position whatever else its metadata says, and is that of the
loudspeaker render the rest of this page describes. Dolby's headphone render
uses its own responses and processing; no number of it is a target here, and
what the fold was tested for is its own consistency (below).

### The HRIR set

oadec carries no set: the responses are data with licences of their own. A
set is two files of one name, which `tools/sofa_to_hrir.py` makes from a SOFA
file (AES69):

```text
python tools/sofa_to_hrir.py D1_48K_24bit_256tap_FIR_SOFA.sofa sadie-d1-48k.wav
```

- `NAME.wav`: two channels (left ear, right ear) of 32-bit IEEE float at the
  set's rate, the responses of the directions one after another, `taps`
  frames each.
- `NAME.json`: what they are.

```json
{
 "format": "oadec-hrir",
 "version": 1,
 "sample_rate": 48000,
 "taps": 256,
 "source": "the SOFA file it was made from",
 "license": "the licence the SOFA file states",
 "directions": [
  [0.0, -90.0, 1.2],
  [0.0, -81.0, 1.2]
 ]
}
```

A direction is azimuth (degrees counter-clockwise from the front, so 90 is
the left), elevation (degrees up) and distance (metres), the spherical
coordinates of SOFA, in the order of the responses. `--hrir` takes either
file. The script reads impulse responses of two receivers (SOFA's
SimpleFreeFieldHRIR, or a file of its shape) at one rate, with no delays, the
listener at the origin facing the front; it needs h5py, which nothing else in
oadec does, and resamples and interpolates nothing.

A free set: **SADIE II** of the University of York (Apache-2.0; Armstrong,
Thresh, Murphy and Kearney, "A Perceptual Evaluation of Individual and
Non-Individual HRTFs: A Case Study of the SADIE II Database", *Applied
Sciences* 8(11), 2029, 2018, doi:10.3390/app8112029). Its subjects D1
(Neumann KU100 dummy head) and D2 (KEMAR) are published at 44.1, 48 and
96 kHz, 8802 directions at 1.2 m; at 48 kHz the responses are 256 taps. Both
hold every loudspeaker of the virtual 7.1.4 at its own direction: no
loudspeaker is more than 0 degrees off. Name the licence where the render is
passed on.

### A set with few directions

Where a set measures no direction near a loudspeaker, that loudspeaker is
heard from the nearest one there is. The run then has one warning line on
standard error, which names every loudspeaker more than 15 degrees from the
direction it takes, and the angle, to a hundredth (to more places where a
hundredth would read 15):

```text
warning: the HRIR set measures no direction within 15 degrees of Ltf (52.24 off), Rtf (52.24 off); each is heard from the nearest one it has
```

The 15 degrees are oadec's own choice, not a standard's and not a measured
limit of hearing. An angle within 10⁻⁹ degrees of 15 counts as 15, which is
not warned about: that much is the rounding of the arithmetic. The warning
changes neither the samples nor the exit code.
The report of `--json` and `--report` has every loudspeaker but the LFE in
`hrir_directions`, warned about or not: `speaker`, its `azimuth` and
`elevation`, the direction taken as `measured_azimuth` and
`measured_elevation`, the angle between the two as `degrees_off`, and `far`,
true above 15 degrees. All angles are in degrees.

### What the fold was tested for

With synthetic responses made by the tests (no set is part of oadec):

- **The fold is the loudspeaker render.** With the unit impulse for every
  ear, each ear is the sum of the virtual 7.1.4 feeds, the LFE at its level,
  to within −120 dB of full scale; through the command, with responses of one
  tap each, each ear is the delayed and weighted sum of the channels of the
  `--render 7.1.4` file of the same stream, to within 10⁻⁶.
- **Energy.** With responses of unit energy (the two ears together), the two
  ears carry the energy of an object to within 0.05 dB, at a loudspeaker and
  between eight of them; the LFE reaches each ear at its level.
- **Direction.** An object in one direction reaches each ear at that
  direction's delay and gain: the near ear first and louder, on the left and
  on the right, at ear level and above.
- **LFE.** A render with the LFE less one without it (`--binaural-lfe off`)
  is the LFE channel of the 7.1.4 file at 0 dB and at +5.5 dB, in both ears,
  to within 10⁻⁶ and 0.01 dB.
- **Forms.** Ears above full scale are kept in the float file and counted.
  In `s24` and `s32` they are the same samples rounded and clipped, not
  wrapped, and the run counts what it clipped. WAVE, CAF, Wave64 and
  headerless files, a mono file of each ear and a stream on standard input
  hold the same samples.
- **The partitioned convolution** is the direct convolution to within −120 dB
  of full scale, with inputs at full scale, responses of one and of many
  partitions, and input that ends inside a block.

With measured responses (round 17), a separate program convolved the 7.1.4
float render with the responses of SADIE II H3 and of Aizu EleWOF
(CC BY 4.0), read from the SOFA files, in double precision. Over six TrueHD
and E-AC-3 JOC streams at 48 and 96 kHz, 14 pairs of a stream and a set, the largest
difference was 7.4 × 10⁻⁹ of full scale and −138 dB of the ear's own peak;
lengths and directions were the same. It says the fold is computed as
described, not how it sounds.

### The binaural exam of round 18

Its thresholds were written before the program was scored, and it was scored
once. A separate program read the measured responses from their SOFA files,
chose the nearest direction itself and convolved the 7.1.4 float render in
double precision. The input was 13 excerpts of TrueHD Atmos and E-AC-3 JOC
programmes, of 40 to 110 seconds, and three synthetic streams, one of them at
96 kHz; the sets were SADIE II H3, Aizu EleWOF at 48 and 96 kHz, room
responses of 17,000 taps, a generated set of 5,000 taps, and four sets with
few directions.

| What | Asked | Found |
|---|---|---|
| Each ear against the reference, 121 pairs of a stream and a set | 10⁻⁶ of full scale, −100 dB of the ear's peak | at most 4.8 × 10⁻⁷ and −140 dB; lengths the same |
| Swapped ears, a shift of one sample, a wrong direction, no LFE | each refused | each refused wherever it can be told, in 93 to 108 pairs |
| LFE off, 0 dB and +5.5 dB | 10⁻⁶ of full scale, 0.01 dB | pass |
| Ears above full scale in `f32`, `s24` and `s32`; every file form; standard input | the same samples, rounded and clipped, not wrapped | pass |
| Directions taken and the warning above 15 degrees | as computed from the set | pass |

Outside the exam, each of the eleven loudspeakers was sounded alone through a
TrueHD stream with three of the sets: the ear of its side was first and
louder every time, and the response of each ear was that of the SOFA file to
within −126 dB.

The peak of the two ears with SADIE II H3 was above full scale in 9 of the 13
excerpts, by up to 7.1 dB, with at most 0.46% of the samples there; without
the LFE by up to 6.4 dB.

What it says is that the fold is computed as described. It does not say that
the render sounds like Dolby's, nor how well a listener places a sound with
ears that are not the ones measured.

## What was measured

Against Dolby's own object renderer, on synthetic scenes encoded by Dolby's
encoders to TrueHD and to E-AC-3 JOC, a slice of each scene at a time, with
thresholds sealed before the renderer was written (60 dB for a point, 45 dB
during a ramp, 100 dB for a bed channel's own loudspeaker). **Meets**: every
slice of the kind meets its threshold. **Approximate**: the geometry agrees
but a level or a shape the documents do not give does not, and the threshold
is not met. **Not measured**: no stream that would show it was measured.

| What | 7.1.4 | 5.1 and 2.0 |
|---|---|---|
| Points at ear level | meets | 2.0 meets; 5.1: 13 of 14 slices, the 14th at 57.9 dB, on a difference 91 dB below full scale |
| Points above ear level, on the edges of the room | meets | meets |
| Points above ear level, inside the room (for example (0.5, 0.5, 0.25)) | approximate when measured: 9 of 10 slices met; at (0.5, 0.5, 0.25) Dolby's render put a little on three top loudspeakers that this one left silent (71 dB and more below full scale). The targets of the top loudspeakers were the cause, and have been Dolby's since round 12: every loudspeaker within 0.01 dB at 40 other points ([below](#the-top-targets-round-12)) | 2.0 meets; 5.1: 9 of 10, the 10th at 58.6 dB, on a difference 92 dB below full scale |
| Gain ramps, TrueHD | approximate, with the timing of then (`stream`; `player`, the default since, is [nearer](#render-timing)): linear in gain; the slowest and fastest ramp slices are below the threshold, the circle meets it | approximate, as for 7.1.4 |
| Gain ramps, E-AC-3 JOC | not judged: the reference chain applied the metadata about 1504 samples late (below) | not judged |
| Beds of 7.1.2, which the encoder carried as objects at the bed positions | meets | meets |
| Warp mode `warping` | (not used) | as the points above, which are rendered with it |
| Warp mode `normal` | (not used) | not measured in this test since the trim was added; before it, the geometry agreed. Rounds 12 and 16 measured it ([Trims](#trims), [Bed channels](#bed-channels)) |
| Warp mode `lo-ro` | (not used) | meets: the 5.1 is the 7.1 render folded and trimmed by the 5.1's configuration (−3.0 dB at the back and at the ceiling), and the 2.0 that 5.1's Lo/Ro, to 0.015 dB on two streams that declare it (below) |
| Warp mode `pro-logic-iix` | (not used) | meets, as `lo-ro`, on two streams that declare it (below), for objects and, since round 16, for the bed channels, on the beds that were measured ([round 16](#the-surround-fold-of-loro-and-pro-logic-iix-round-16)) |
| Automatic trim | (none to apply) | see below |
| The stream's own trims | meets: configurations 1, 2, 4, 5, 7 and 8 on their layouts, with the surround trim giving way to the height trim above ear level ([Trims](#trims)) | meets: configuration 1 on 5.1, and on 2.0 through its Lo/Ro (bed channels) |
| Bed channels as beds | meets: E-AC-3 JOC bed channels are panned and trimmed at their positions. Round 15 measured TrueHD bed trims and distribution ([Bed channels](#bed-channels)) | meets for E-AC-3 JOC with room balance |
| Size, zones, snap, divergence, screen | not rendered | not rendered |

The automatic trim was measured on two masters of a test signal, one of ten
bed channels and one of an object moved through eight positions, encoded by
Dolby's encoders, with thresholds sealed beforehand (0.05 dB for a bed
channel, 0.15 dB for an object, as the level relative to the front left and
each channel's share). The encoders carried the bed master as an LFE bed and
objects at the other nine bed positions, so its "bed channels" below are
objects, and the LFE:

- **7.1, against the 7.1 presentation Dolby's TrueHD encoder rendered**:
  beds within 0.007 dB. Objects within 0.04 dB in level; the share of a
  channel 25 to 28 dB below the main one differs by up to 0.5 dB, where the
  encoder moves an object in steps of metadata and the slice measured holds
  the last of them (after them it agrees to 0.0 dB on those positions, and
  to 0.24 dB at one position half way between the front and the side). The
  object threshold is not met.
- **5.1, against Dolby's Reference Player rendering the E-AC-3 JOC
  encoding**: objects within 0.014 dB; nine of the ten bed channels within
  0.004 dB, and the LFE 0.22 dB lower in Dolby's render. The same LFE through
  Dolby's TrueHD decoder and consumer renderer is within 0.004 dB of this one,
  so the difference is of the E-AC-3 chain; the bed threshold is not met.
- **2.0**: not judged against the Reference Player's 2.0 of the JOC
  encoding, which is not of the objects alone (above); Dolby's consumer
  renderer gave the TrueHD bed master's 2.0 as the Lo/Ro of its trimmed 5.1,
  to 0.018 dB.

The stream's own trims were measured on one master of an object moved
through eight positions along the left wall (front, a quarter back, half
way, back, at ear level, then half way up at the front and at the ceiling
at the front, half way and back), with a surround trim of −6 dB in
configuration 1 and a surround trim of −6 dB and a height trim of −9 dB in
configuration 8, encoded to E-AC-3 JOC by Dolby's encoder, which carried
them, and rendered by Dolby's Reference Player to 5.1 and 7.1.4. The level
of each position, relative to the first:

- **Dolby's render applies them**: on 5.1 the surround trim of
  configuration 1 in place of the automatic trim, on 7.1.4 those of
  configuration 8. At every position but the ceiling away from the front
  it agrees with the text to within 0.31 dB (5.1: 0.05 dB; this renderer,
  on 5.1, 0.03 dB).
- **At the ceiling it leaves the surround trim out**: at the ceiling half
  way and at the back, 7.1.4 is at −9 dB, the height trim alone, where
  pseudocode 17 adds the two to −15 dB, and 5.1 at 0 dB where the text
  gives −6 dB. No position between ear level and the ceiling away from the
  front was measured on that stream.

Two later measurements (round 11) filled that in. The first moved an object
over a grid of the left wall and ten points inside the room with two sets of
trims in six configurations, and found the surround trim giving way to the
height trim linearly in Z on every layout, where the text's sum was up to
9 dB away. The rule, `tY·(1 − Z) + h·Z`, was then written down and sealed
before a second measurement on a new master, with other trims and positions
on the encoder's grid: 76 points a layout, every one within 0.006 dB, on 5.1,
7.1, 5.1.2, 7.1.2, 5.1.4 and 7.1.4. This renderer now applies it
([Trims](#trims)). Dolby's automatic trim, measured on the first grid, was
within 0.006 dB of this renderer's pseudocode 16 on every layout, away from
ear level too.

The 5.1 of the Lo/Ro and Pro Logic IIx warp modes was measured on four
streams (two of each, 33 and 12 positions): Dolby's 5.1 is its 7.1 of the
same stream folded as the guide gives and trimmed by the 5.1's configuration
(−3.0 dB at the back and at the ceiling, where the 7.1's own trim is
−1.5 dB), within 0.015 dB at every position; Dolby's 2.0 of those streams is
the Lo/Ro of that 5.1, within 0.001 dB. These figures are of the level over
all loudspeakers together, in which this renderer was within 0.014 dB of
Dolby on all four with the fold gains used at the time. A subsequent
input/output measurement isolated the Pro Logic IIx surround shares. The
renderer uses √3/2 (about −1.25 dB) on the same side and 1/2 (about −6.02 dB)
on the opposite side, replacing the guide's approximate −1.2 and −6.2 dB.

**Films, held out.** Twelve titles (eight TrueHD, four E-AC-3 JOC, two 30 s
windows each), rendered to 2.0, 5.1 and 7.1.4 and compared with Dolby's
consumer renderer once, with a rule sealed before the run (every loudspeaker
at least 30 dB above the difference and all but the worst at least 35 dB):
**not met**. Of the 19 windows that could be measured, 3 met it in 2.0, none
in 5.1 and 9 in 7.1.4. The two causes measured were the automatic trim,
which the renderer did not apply then, and the top loudspeaker targets of
TS 103 448 annex A, which it did not use then.

**The same windows after both were added**, a development measurement and
not a test (the held-out set had been used): 2.0 met in 19 of 19 windows,
5.1 in 18 of 19, 7.1.4 in 14 of 19 (TrueHD 10 of 11, E-AC-3 JOC 4 of 8).

The E-AC-3 JOC reference was decoded and rendered by Dolby's tools with their
delay compensation on; with it, the reference cuts 1473 samples from the
audio and not from the metadata, so its events land about 1504 samples after
the audio they belong to. The slices of a JOC scene that move are judged by
that offset and not by the renderer; with the offset taken out, the moving JOC
slices meet their thresholds. The judgements above are of today's decode, with
no offset applied.

Against an independent implementation of the same documents, written apart
from this one, the gains of 225 points and 17 bed channels in every layout
agreed to 10⁻¹², and four rendered streams in every layout to one or two
least significant bits of the 32-bit float output. That check is of the
first version of the renderer (round 10), with the loudspeakers where
BS.2127-1 has them, the top ones on the walls: before the targets of
TS 103 448 annex A and before the changes of round 12. It has not been
repeated since.

### The exam of round 11

Round 11 set the render against Dolby's own on films and series that were
held out from the making of the renderer and chosen and sealed, with the
rules below, before the exam: eight E-AC-3 JOC titles and ten TrueHD titles,
two windows of 30 seconds each, at places sealed beforehand, in 2.0, 5.1 and
7.1.4. Dolby's render of the same stream was the reference, aligned to the
sample. Each loudspeaker of a window has the SNR of the reference against
the difference; a loudspeaker whose difference is 100 dB or more below full
scale is at the floor and passes. A window passes when its worst loudspeaker
is at 30 dB or more and every other at 35 dB or more. A codec in a layout
leaves "experimental" when at least 75% of its planned windows can be
measured, at least 90% of those pass, and no window's worst loudspeaker is
below 25 dB. A second scorer, given only the sealed rules and the windows,
reached the same six verdicts and the same failing windows.

| | 2.0 | 5.1 | 7.1.4 | Verdict |
|---|---|---|---|---|
| E-AC-3 JOC | 16 of 16 windows pass | 16 of 16 | 16 of 16 (worst loudspeaker of any window 38.2 dB) | not experimental |
| TrueHD | 14 of 14 measured pass | 14 of 14 | 12 of 14 | not measurable: experimental then; 5.1 and 7.1.4 passed [in round 12](#the-truehd-exam-of-round-12), 2.0 [in round 13](#the-truehd-exam-of-round-13) |

The exam was taken with the targets of the top loudspeakers that 0.14.0 has,
0.25 and 0.75 of the room, and not with those of round 12 ([The top
targets](#the-top-targets-round-12)). It could not be scored again with them:
the windows of Dolby's render of the JOC titles had not been kept. Round 12
rendered the 48 JOC windows again instead, with the build of the exam, with
0.14.0 and with the new targets, as a check for a regression on material
already spent, and no new verdict. The first two give the same samples in every
window. The new targets change none in 2.0 and 5.1, and in 7.1.4 none in 14 of
the 16 windows, so the figures of the exam hold for those 46. The other two
change on the top loudspeakers alone. For one of them, what the exam had
recorded of the old difference, with the change measured now, bounds the new
SNR: 60 dB or more on each of the four, so the window passes. For the other,
the window with the 38.2 dB of the table, such bounds did not settle it, and
Dolby's render of that title was made once more, with the call of the exam.
Against it the build of the exam gives the figures the exam had recorded for
both windows of the title, to the last digit. With the new targets the
difference in that window falls from -99.6 to -141.6 dBFS on Ltf and from
-101.4 to -144.9 dBFS on Rtf (38.2 to 80.2 dB and 39.3 to 82.8 dB of SNR), and
on the top rear pair the SNR rises from 9 to 64 dB; every loudspeaker is at the
floor, and the window passes. So the rule of the exam would still hold for
E-AC-3 JOC in 7.1.4 with the new targets: 16 of 16 windows pass, and no
loudspeaker above the floor is below 60 dB.

TrueHD could not be measured: the reference tool stops early on long
streams, before the second window of four titles, and it refused one title
for which no spare was left, so 14 of 20 planned windows were measured,
fewer than the 75% the rule asks. Of those, 2.0 and 5.1 pass every one; in
7.1.4 two windows of one title fall short on the top rear loudspeakers (32
dB, and 6 dB in a quiet passage), and do the same when Dolby's decoded
objects are rendered with oadec's reading of the metadata: what differs
there is the render or the reading of the metadata, not the decoded
objects (round 12 found it in the render: [the top
targets](#the-top-targets-round-12)). The objects themselves, set against Dolby's decoded objects, were
at the floor in every measured window of both codecs.

### The TrueHD exam of round 12

Round 12 took the exam of TrueHD again, with the targets of the top
loudspeakers of round 12 and rules sealed before it as in round 11, the
thresholds the same: twelve titles and six spares, held out from the making of
the renderer and chosen and sealed beforehand, two windows of 30 seconds each.
Dolby's reference refused to give the objects of 9 of the 18 titles, so 9
were measured: 18 of the 24 planned windows in each layout, the fewest the
rule accepts. A second scorer, written apart from the first, reached the same
verdicts.

| | 2.0 | 5.1 | 7.1.4 |
|---|---|---|---|
| TrueHD | 15 of 18 windows pass | 18 of 18 | 18 of 18 |
| Verdict | experimental then; it passed [in round 13](#the-truehd-exam-of-round-13) | not experimental | not experimental |

2.0 fell short on two titles. In one window Dolby's reference clips at full
scale and oadec, whose output is floating point, does not: the left
loudspeaker is at 24.6 dB, below the 25 dB the rule allows any
window, and almost all of its difference lies in the samples above full
scale. The 5.1 and 7.1.4 of that window pass (48.4 and 34.2 dB). On the
other title the 2.0 render ended with an error (exit 7), and the rule counts
both its windows as failed; its 5.1 and 7.1.4, each a render of its own,
passed. Every other window passed, most of them with every loudspeaker at
the floor.

### The TrueHD exam of round 13

Round 13 scored three 30-second windows from each of 12 held-out titles,
giving 36 windows per layout. The selection and thresholds were sealed
before any title was opened. The reference refused one of the 13 titles
tried, and the next title in the sealed order took its place. Two
independent scorers agreed.

| Layout | Windows passed | Verdict |
|---|---|---|
| 2.0 | 36 of 36 | No longer experimental |
| 7.1 | 36 of 36 | No longer experimental |
| 5.1.2 | 36 of 36 | No longer experimental |
| 7.1.2 | 36 of 36 | No longer experimental |
| 5.1.4 | 36 of 36 | No longer experimental |
| 9.1.6 | 28 of 36 | Remained experimental then; it passed [in round 14](#the-truehd-exam-of-round-14) |

The lowest speaker score across the five passing layouts was 49.9 dB in
5.1.4. In 9.1.6, eight windows had a speaker below 25 dB. The reference
output clips at full scale, so the scorers clipped oadec's floating-point
output to the same range. They also recorded the unclipped scores. Without
clipping, one 2.0 window would fall to 24.8 dB. The round 12 verdict for 2.0
still stands for that exam.

### The E-AC-3 JOC exam of round 13

Round 13 scored two 30-second windows from each of ten held-out titles,
giving 20 windows per layout. The selection and thresholds were sealed
before any title was opened. The reference accepted all ten titles. Two
independent scorers agreed.

| Layout | Windows passed | Verdict |
|---|---|---|
| 7.1 | 20 of 20 | No longer experimental |
| 5.1.2 | 20 of 20 | No longer experimental |
| 7.1.2 | 20 of 20 | No longer experimental |
| 5.1.4 | 20 of 20 | No longer experimental |
| 9.1.6 | 15 of 20 | Remained experimental then; it passed [in round 14](#the-e-ac-3-joc-exam-of-round-14) |

The lowest speaker score across the four passing layouts was 63.3 dB.
In 9.1.6, five windows had a speaker below 25 dB. Four titles asked for
the Lo/Ro downmix warp mode. All eight of their windows passed in both
5.1.2 and 5.1.4. The reference output was floating point. Scoring applied
no gain or clipping.

### The TrueHD exam of round 14

Round 14 took the 9.1.6 exam again with the [new ceiling
targets](#the-916-targets-round-14). The thresholds, titles and windows were
sealed before any title was opened. The plan was three 30-second windows
from each of 12 held-out titles. Of the 13 titles tried, the reference
opened the objects of ten, so 30 of the 36 planned windows were measured.
The rule asks for at least 27. Two independent scorers agreed.

| Layout | Windows passed | Verdict |
|---|---|---|
| 9.1.6 | 29 of 30 | No longer experimental |
| 7.1.4, for information | 30 of 30 | Unchanged |

In the window that did not pass, Rtm was at 31.1 dB and Ltm at 32.2 dB. The
rule asks for 35 dB on every speaker but the lowest. No speaker of any
window fell below the 25 dB that would have failed the layout. The lowest
speaker score in 7.1.4 was 52.1 dB. Each speaker of 9.1.6 carried sound in
at least ten windows, the wide pair in the fewest.

The reference opened two of the ten titles as they were, one after a startup
preparation, and seven as a copy with changed header fields. oadec renders
each of those seven copies and its original to the same samples in the exam
windows. The scoring scripts stopped on one title, at a termination word that
cuts no samples. That word was declared to them by hand, before any score was
seen.

### The E-AC-3 JOC exam of round 14

The JOC exam used two 30-second windows from each of ten held-out titles,
sealed in the same way. The reference opened all ten as they were. Two
independent scorers agreed.

| Layout | Windows passed | Verdict |
|---|---|---|
| 9.1.6 | 20 of 20 | No longer experimental |
| 7.1.4, for information | 20 of 20 | Unchanged |

In 9.1.6 every speaker of every window was at the floor. The largest
difference was below −111 dBFS.

Every title of both exams has an LFE bed and objects only. The exams
therefore say nothing about full channel beds in 9.1.6. The render of those
differed from Dolby's then; rounds 15 and 16 measured them and changed it, and
sealed exams on synthetic streams then passed within 0.006 dB
([Bed channel distribution](#bed-channel-distribution)).

### The top targets (round 12)

The two windows that fell short in round 11 differed in level alone, on the
quiet side of a pair of top loudspeakers: an object near the top front pair
reached the top rear at −26.2 dB of the front in Dolby's render and −31.9 dB
in this one. Every such level, in those windows and in the renders kept from
round 11, is that of the same panner with the top targets at 15/62 and 47/62
of the room, the points of the OAMD position code (x and y in 62nds), in
place of the 0.25 and 0.75 of TS 103 448 tables A.5 to A.8. An object at
15/62 or further out sounds the one top loudspeaker, and one a step further
in, at 16/62, its neighbour at 0.049, where 0.25 gave 0.025.

That rule and the gains it gives were written down before a measurement on
new material: one object of noise at 40 points (the ceiling, and three
heights below it) and the reference at the start and the end, encoded to
TrueHD by Dolby's encoder and rendered by Dolby's consumer renderer to
7.1.4, 5.1.4, 7.1.2 and 5.1.2. Every loudspeaker at every point was within
0.0082 dB of the rule, and the silent ones within 0.00001 of nothing. With
the targets at 0.25 and 0.75 the quiet loudspeakers were up to 5.7 dB too
low, counting those that such a render has above −35 dB of the object; below
that the error is larger, up to 11.5 dB on a loudspeaker that Dolby's render
has at −52 dB.

With it the two windows, rendered again (a development measurement and not a
test, as the title had been opened), agree on every loudspeaker: the worst
at 83 dB, where it had been 32 dB, and at 61 dB, where it had been 6 dB.
The round 12 change affected the top loudspeakers of those four layouts
and the virtual 7.1.4 layout of binaural. The 9.1.6 change arrived in
[round 14](#the-916-targets-round-14).

### The 9.1.6 targets (round 14)

The 9.1.6 object panner uses the same top front and back targets as 7.1.4
and the same top middle targets as 7.1.2. In room coordinates those are
X = 15/62 and 47/62, and Y = 15/62, 31/62 and 47/62 from front to back.
The wide targets are at the side walls, Y = 10/62.

One noise object was encoded in TrueHD Atmos and in E-AC-3 JOC, at 40
positions read back from each stream. Over the middle 0.5 seconds at each
position, the measured Dolby gains agreed within 0.0082 dB on every
speaker predicted above −35 dB of the decoded object. Every speaker
predicted silent carried exactly zero samples over those intervals.

The round 13 exams used the earlier targets. In a development recheck
with the new targets, all 56 of those windows met the round 13 window rule.
The exams of round 14 then tested the new targets on held-out titles.

On an E-AC-3 JOC bed with automatic trim, Dolby sent Ls to Lss at 0.894
and Lw at 0.448. It sent Tfl to Ltf at 0.816 and Ltm at 0.578, and Tbl to
Ltb at 0.816 and Ltm at 0.578. The distribution flag selects the measured
splits for supported beds. Automatic trim applies zero attenuation in
9.1.6. Round 15 TrueHD measurements with the distribution flag off
found configuration 8 trim at the nominal input positions for front,
side, back, height and wide channels. The ordinary routes stayed
speaker-anchored.

### The surrounds of 5.1.2 and 5.1.4 (round 12)

TS 103 448 annex A pans 5.1.2 and 5.1.4 with the surround pair at the sides,
and says nothing of a warp mode. Dolby's render has the pair there for a
stream that declares `warping`, and at the back wall for one that declares
`normal`: the ear level of both layouts is then that of the 5.1 of `normal`.
An object between the two heights is shared between ear level and ceiling as
ever, by its height alone, and the share of ear level is spread so. The top
loudspeakers and the trims are the same under both.

The rule, the points and what would count as a pass were sealed before the
first measurement: one object of noise at 38 new points and the reference at
the start and the end, encoded to E-AC-3 JOC by Dolby's encoder once under
`normal` and once under `warping`, and rendered by Dolby's consumer renderer
to both layouts. Every loudspeaker at every point was within 0.0081 dB of
the rule, the top loudspeakers were the same under the two modes, and the
control under `warping` was within 0.0079 dB of the surrounds at the sides.

With the surrounds at the sides, as this render had them before, a `normal`
stream was up to 11.7 dB away on the loudspeakers that such a render has
above −35 dB of the object. That figure leaves out the loudspeakers it had
silent: at 19 of the 40 points it gave nothing to a front loudspeaker that
Dolby's render has above −35 dB, the loudest at −5.8 dB in 5.1.2 and at
−5.1 dB in 5.1.4, for an object by the side wall just behind the middle of
the room.

In round 12 this was measured on E-AC-3 JOC alone. Round 16 measured TrueHD
streams that declare `normal` too, on 2.0 to 9.1.6 ([Trims](#trims),
[Bed channels](#bed-channels)).

The bed channels L to Tbr are not moved: rendered as objects, they were
measured in round 11 on a stream that declares `normal`, with the pair at the
sides. Lw, Rw, Tsl and Tsr do have the pair at the back under `normal`
([Bed channels](#bed-channels)).

Under `lo-ro` and `pro-logic-iix`, 5.1.2 and 5.1.4 fold the matching 7.1.2
and 7.1.4 render, with the fronts and heights passed through. The left
surround is Lss + n·Lrs + f·Rrs, and the right surround uses the mirror
of that row. Lo/Ro uses n = 1 and f = 0. Pro Logic IIx uses the measured
n = √3/2 and f = 1/2. The output layout supplies the trim, evaluated at
the original source position. The same rows fold ordinary objects and
bed channels rendered as objects.

The figures of this section and of the one above it are of Dolby's output set
against the input that was encoded; the targets they are compared with are
those of TS 103 448 annex A.

#### The surround fold of Lo/Ro and Pro Logic IIx (round 16)

This is **measured Dolby behaviour**. The rule was found on three synthetic
TrueHD scenes and written down, together with the thresholds,
before an exam on new material. In that exam every bed channel, with and
without distribution, and every object at or above ear level met the
threshold on 2.0, 5.1, 5.1.2 and 5.1.4, the furthest 0.0097 dB off. On three
windows of films under `lo-ro` the level difference of the surrounds fell
from up to 2.64 dB to 0.007 dB, and the residual of Ls and Rs from between
−15 and −19 dB to between −63 and −68 dB.

The exam on synthetic material **did not pass as a whole**: rows failed on
the control layouts, and on these four for objects below ear level and for
the LFE of the 2.0. Two causes were in the render and not of this fold:
the trim of objects below ear level, corrected since ([Trims](#trims)), and
streams' own trims of −36 dB, 0.010 to 0.014 dB off. The third was the
scoring of an LFE channel that is silent in both 2.0 renders.

The second sealed exam of the round, with that trim corrected, **did not
pass either**: under these two modes 36 levels of objects at or above ear
level missed the 0.01 dB limit, by less than 0.005 dB. The layouts without a
fold and the other two warp modes miss it in the same way, so the fold is not
the cause. Fitted freely to Dolby's 7.1, 7.1.2 and 7.1.4 renders of these
streams afterwards, the shares came out within 0.0001 of the ones above.
The beds, a plain 5.1 without distribution, met every limit.

Not measured: a bed with a single back channel, distribution of a plain 5.1
or 5.1.2 bed under these two modes (the measured split of the 7.1 layouts is
folded there too), and the behaviour in time (a position ramp, or a
change of warp mode within a stream). The bed readings that are not the
default use the same shares on 2.0 and 5.1, also not measured, and are not
folded on 5.1.2 and 5.1.4.

### Speed

The whole command, from the stream to the WAVE file, against the object decode
it rides on (`--format damf`), as the median of five runs on one machine:

| Stream (60 s) | `--format damf` | `--render 7.1.4` | `--render 5.1` |
|---|---|---|---|
| TrueHD, 16 elements | 0.85 s (70×) | 0.93 s (65×) | 0.98 s (61×) |
| E-AC-3 JOC, 15 objects and a bed channel | 0.99 s (60×) | 0.97 s (62×) | 0.94 s (64×) |

The renderer alone runs at about a thousand times real time to 7.1.4; the
rest is the decode, and a render writes less than an object file does.

`--render binaural`, through a set of 256 taps (SADIE II D1 at 48 kHz),
ran the same streams at 46× and 44× real time, against 47× and 51× for
`--render 7.1.4` in the same runs (the median of seven runs each, on a
machine running other work, so slower than the table). The fold alone, the
eleven loudspeakers convolved to the two ears, runs at about 280 times real
time.

# Rendering to loudspeakers (`decode --render`), experimental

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

The renderer is experimental. What it does is taken from open documents only,
and where it was measured against Dolby's own object renderer the result is
in [What was measured](#what-was-measured), including where it is only
approximate.

## The command

- **Input**: a TrueHD stream whose presentation 3 is an Atmos object
  programme, or an E-AC-3 stream with JOC objects. Anything else is refused
  before an output is opened (exit 2), with the reason the stream gave.
- **Layouts**: `2.0`, `5.1`, `5.1.2`, `5.1.4`, `7.1`, `7.1.2`, `7.1.4`,
  `9.1.6`; and `binaural`, for headphones ([below](#binaural-headphones)).
- **Output**: 32-bit IEEE float samples, interleaved in the layout's channel
  order: a `WAVE_FORMAT_EXTENSIBLE` file with `--format wav` (the default,
  RF64 past 4 GiB), headerless little-endian samples with `--format pcm`, a
  CAF or Wave64 file with `--format caf` or `w64`. A float render is not
  clipped: a sample above full scale stays in the file, and the run says how
  many there were. `--sample-format s24` or `s32` writes integers instead, by
  the rule of [`output.md`](output.md): a sample at +1.0 or above, or below
  -1.0, is clipped (-1.0 itself is the smallest integer, and kept), and the
  run counts what it clipped and says the gain that would have avoided it, on
  stderr, never silently; the exit code is not changed.
  `--split-mono` writes a mono file of each loudspeaker, named by it
  (`film.Ltf.wav`), with its own speaker bit (below).
- **Options that apply**: those of the object decode of the stream:
  `--keep-duplicates` and `--on-error` for TrueHD; `--no-dither`, `--no-tpnp`,
  `--ecpl-spec`, `--aht-coupling-fill`, the JOC readings and `--joc-compat` for
  E-AC-3; `--warp-mode` for 5.1 and 2.0 (below). `-p` may be given only as 3.
- **Refused**: `--format damf` or `adm`, `-o -`, `-p all` and
  `--programme all`, the options of an object file (`--no-bed-conform`,
  `--all-events`, `--dolby-origin-tag`, `--loss-report`, `--isf`,
  `--adm-allow-non-profile-rate`, `--fps`, `--adm-interpolation`,
  `--trim-mode`), `--order`, `--warp-mode none` (which names no mode in an
  object file) and any `--warp-mode` of a layout other than 5.1 and 2.0, the
  reports and stream options of a decode of
  channels (`--json`, `--report`, `--pipeline-stats`, `--on-layout-change`,
  `--start`), `--core-only`, `--decorrelate`, `--programme` and `--joc-tap`.
- **What it says**: the summary of the object decode, with the line of what
  was written beginning `render LAYOUT:`, and lines beginning `render:` for
  the warp mode a 5.1 or 2.0 followed, a WAVE mask that could not be written,
  intermediate-spatial-format objects that were not rendered, events of
  elements the audio has no column of ([below](#where-a-render-stops)),
  events that arrived late and samples above full scale. What the stream said
  that the programme model does not carry (distance, divergence, trim
  configurations, a change of warp mode) is counted in the loss lines, under
  `render:`. None of it is a declared loss: a render does not exit 4
  (`docs/exit-codes.md`). The warp mode and the trims are of the 5.1 and 2.0
  downmixes; a layout rendered as it is, 7.1.4 and binaural among them, uses
  neither, so what the stream says of them, or a change of it, is no loss to
  it and is not counted.

### Where a render stops

- **A sample that is not a finite number**: the render stops there with an
  error (exit 2) rather than write it; the samples before it stay in the file.
  No reading of the command line makes one; `--binaural-lfe` refuses a level
  whose gain no 32-bit float holds (above 770.6 dB).
- **TrueHD whose major sync and first Object Audio Metadata disagree**: the
  audio is laid out as the major sync says, an element a column, and the
  events find their element by id, as the DAMF writer writes them. Where the
  two agree column for column and the metadata has more elements at the end,
  the render goes on as the DAMF writer does: the events of the elements
  beyond the audio are left out (they have no column), and the run says how
  many and of which ids. Where an element moves to another column (the major
  sync says no LFE and the metadata has one), an event would reach the audio
  of another element: the render is refused before anything is written
  (exit 2).
- **E-AC-3 whose sampling frequency changes part way**: a render is of one
  rate (a WAVE header, the responses of a binaural set), so it ends at the
  first frame group of the new rate, in every layout, as a TrueHD decode ends
  at a configuration change: what came before is kept, the run says where it
  stopped, and it exits 7 (a mid-stream configuration change).

### Channel order and WAVE mask

The channels are in the bit order of the `WAVEFORMATEXTENSIBLE` channel mask,
with the top middle and wide pairs, which have no bit, last. The 5.1 surround
pair is written with the side bits, as oadec's TrueHD decode writes Ls and Rs.

| Layout | Channels | `dwChannelMask` |
|---|---|---|
| 2.0 | L R | `0x3` |
| 5.1 | L R C LFE Ls Rs | `0x60F` |
| 5.1.2 | L R C LFE Ls Rs Ltf Rtf | `0x560F` |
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
| Loudspeaker positions of 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.4 | ITU-R BS.2051-3 (systems 0+2+0 to 4+7+0), at the allocentric positions of ITU-R BS.2127-1 clause 11.2 |
| 7.1.2 and 9.1.6, which BS.2051 does not define | the top middle and wide pairs at the positions ETSI TS 103 420 annex B (table B.10) gives the bed channels of the same role |
| Objects | the Cartesian point source panner of ITU-R BS.2127-1 clause 7.3.10, the object's gain applied |
| Bed channels | BS.2127-1 clause 8 (DirectSpeakers), at the positions of TS 103 420 annex B; LFE beds to the LFE |
| Timing | BS.2127-1 clauses 6.4.1 and 7.2: an element is silent until its first event, which takes effect at once; a later event moves the gains linearly over its ramp (`ramp_duration`, TS 103 420 clause 5.3.2) |
| 5.1 | the option of the Dolby Atmos Renderer user's guide (v5.5, clause 11.2) the programme's `warp_mode` names: "Direct render" (`normal`), "Direct render with room balance" (`warping`: the object's position scaled as TS 103 420 table 32 gives it, the back half of the room to the surrounds), "Lo/Ro" and "Dolby Pro Logic IIx" (rendered to 7.1 and folded as the guide gives) |
| 2.0 | the guide's Lo/Ro of that 5.1 (clause 11.2): Lo = L + C·(−3 dB) + Ls·(−3 dB), the same on the right, the LFE dropped |

The warp mode of 5.1 and 2.0 is the stream's: that of its first Object Audio
Metadata payload (of a TrueHD stream, the first whose elements fit their
sizes). A stream that declares none is read as warping, as Dolby's encoders
read a DAMF set that names none (`docs/dolby-tools.md`), and the run says so.
`--warp-mode` chooses another. The other layouts are rendered directly and
take no `--warp-mode`. Warping here is the fixed scaling TS 103 420 publishes
for the warp mode, the same for every object; there is no screen-related
warping and no adaptive warping.

What is not rendered: an object's size (every object is a point), zone
constraints, the elevation flag (`b_enable_elevation` of TS 103 420: an
object whose flag is off is panned as any other), snap, divergence, the screen reference, trims and the trim bypass. Intermediate-spatial-format objects are silent: no public source gives
their positions (the run counts them). An Atmos renderer of Dolby's does more
than this one, and no coefficient here was fitted to Dolby's output: where the
documents leave a choice, a measurement chose between documented readings
and nothing else.

`oadec-render` also has readings that are not the default, kept for
measurement and not reachable from the command line: 5.1 and 2.0 panned
directly to their own loudspeakers (BS.2127-1), bed channels by the
BS.2127-1 mapping rules of table 16, and a ramp that moves the position
instead of the gains.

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
| Responses | each loudspeaker takes the left and right response of the measured direction of the set nearest to its own (the smallest angle; of two at the same angle the first of the set; distance plays no part). There is no interpolation between directions. The run says, for each loudspeaker, the direction it took and how many degrees off it is |
| Convolution | overlap-save in the frequency domain, in double precision: a response of up to 1024 taps in one partition (transforms of four times its length rounded up to a power of two), a longer one in uniform partitions of 1024 (Wefers, *Partitioned convolution algorithms for real-time auralization*, 2015). No latency is added: each output sample is the causal convolution of the input up to it |
| LFE | no HRIR: added to both ears at +5.5 dB, the level the Dolby Atmos Renderer user's guide v5.5 gives its binaural headphone output (clause 9.1, p. 48; clause 23.2, p. 200: "LFE signal is added to the binaural headphone output at +5.5 dB"). `--binaural-lfe DB` gives another level, `--binaural-lfe off` leaves it out |
| Level | nothing is limited or clipped: the float file keeps every sample, the run counts those above full scale and gives the peak of the two ears |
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
- **The partitioned convolution** is the direct convolution to within −120 dB
  of full scale, with inputs at full scale, responses of one and of many
  partitions, and input that ends inside a block.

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
| Points at ear level | meets | approximate: the channel ratios agree; a level common to every channel differs by up to 3 dB with the position (none at the front row), the guide's default trims applied by a law no document gives |
| Points above ear level, on the edges of the room | meets | approximate, as above |
| Points above ear level, inside the room (for example (0.5, 0.5, 0.25)) | approximate: the top loudspeakers' positions inside the room are in no document; the corners of BS.2127-1 and TS 103 420 are used | approximate |
| Gain ramps, TrueHD | approximate: linear in gain; the slowest and fastest ramp slices are below the threshold, the circle meets it | approximate |
| Gain ramps, E-AC-3 JOC | not judged: the reference chain applied the metadata about 1504 samples late (below) | not judged |
| Beds of 7.1.2 (as the encoder carried them) | meets | approximate |
| Warp mode `warping` | (not used) | approximate: the geometry agrees (channel ratios within 0.01 dB), the level as above |
| Warp mode `normal` | (not used) | approximate, as above |
| Warp mode `lo-ro` | (not used) | approximate: on one E-AC-3 stream that declares it, six static objects, the channel ratios of the guide's 7.1 fold agree to 0.01 dB and the level is the common one above; read as warping, an object half way to the back is 0.5 dB off in its ratios |
| Warp mode `pro-logic-iix` | (not used) | not measured: no stream declaring it was measured |
| Trims, trim bypass | not rendered | not rendered: a front object meets, one at the back or above is 3 to 6 dB louder than Dolby's |
| Size, zones, snap, divergence, screen | not rendered | not rendered |

The E-AC-3 JOC reference was decoded and rendered by Dolby's tools with their
delay compensation on; with it, the reference cuts 1473 samples from the
audio and not from the metadata, so its events land about 1504 samples after
the audio they belong to. The slices of a JOC scene that move are judged by
that offset and not by the renderer; with the offset taken out, the moving JOC
slices meet their thresholds. The judgements above are of today's decode, with
no offset applied.

Against an independent implementation of the same documents, written apart
from this one, the gains of 225 points and 17 bed channels in every layout
agree to 10⁻¹², and four rendered streams in every layout to one or two
least significant bits of the 32-bit float output.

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

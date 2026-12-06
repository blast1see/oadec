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
  `9.1.6`.
- **Output**: 32-bit IEEE float samples, interleaved in the layout's channel
  order: a `WAVE_FORMAT_EXTENSIBLE` file with `--format wav` (the default,
  RF64 past 4 GiB), headerless little-endian samples with `--format pcm`. A
  render is not clipped: a sample above full scale stays in the file, and the
  run says how many there were.
- **Options that apply**: those of the object decode of the stream:
  `--keep-duplicates` and `--on-error` for TrueHD; `--no-dither`, `--no-tpnp`,
  `--ecpl-spec`, `--aht-coupling-fill`, the JOC readings and `--joc-compat` for
  E-AC-3; `--warp-mode` for 5.1 and 2.0 (below). `-p` may be given only as 3.
- **Refused**: `--format damf` or `adm`, `-o -`, `-p all` and
  `--programme all`, the options of an object file (`--no-bed-conform`,
  `--all-events`, `--dolby-origin-tag`, `--loss-report`, `--isf`,
  `--adm-allow-non-profile-rate`, `--fps`, `--adm-interpolation`,
  `--trim-mode`), `--order`, the reports and stream options of a decode of
  channels (`--json`, `--report`, `--pipeline-stats`, `--on-layout-change`,
  `--start`), `--core-only`, `--decorrelate`, `--programme` and `--joc-tap`.
- **What it says**: the summary of the object decode, with the line of what
  was written beginning `render LAYOUT:`, and lines beginning `render:` for
  the warp mode a 5.1 or 2.0 followed, a WAVE mask that could not be written,
  intermediate-spatial-format objects that were not rendered, events that
  arrived late and samples above full scale. What the stream said that the
  programme model does not carry (distance, divergence, trim configurations,
  a change of warp mode) is counted in the loss lines, under `render:`, and
  exits 4 as an object output does (`docs/exit-codes.md`).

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
the run says so.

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
constraints, snap, divergence, the screen reference, trims and the trim
bypass. Intermediate-spatial-format objects are silent: no public source gives
their positions (the run counts them). An Atmos renderer of Dolby's does more
than this one, and no coefficient here was fitted to Dolby's output: where the
documents leave a choice, a measurement chose between documented readings
and nothing else.

`oadec-render` also has readings that are not the default, kept for
measurement and not reachable from the command line: 5.1 and 2.0 panned
directly to their own loudspeakers (BS.2127-1), bed channels by the
BS.2127-1 mapping rules of table 16, and a ramp that moves the position
instead of the gains.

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

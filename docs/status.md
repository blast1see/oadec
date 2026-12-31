# Status and verification

See the [README](../README.md) for downloads and the quick start.

## Status

| Milestone | State | Evidence |
|---|---|---|
| TrueHD framing, major sync, `info`, `verify` | done | six films, every integrity counter zero |
| Substream syntax (restart/block headers, matrices, filters, Huffman) | done | 24 million segments, zero parity or CRC failures |
| Presentations 0–2 (2 / 6 / 8 channels) | done | **bit-exact** with FFmpeg over six whole films |
| DVD-Audio (MLP, the FBB syntax) | done | the 96 kHz six-channel stream Meridian's own encoder wrote decodes identical to FFmpeg on every channel, five of them identical to their source files over 30 s; FFmpeg's FATE sample and four FFmpeg-written fixtures identical too ([docs/truehd.md](truehd.md#fbb-dvd-audio)) |
| Presentation 3 (16-channel objects, restart sync `0x31EC`) | done | **bit-exact with the Dolby decoder's own object output** on every presentation it opens at a dialogue normalisation of −31 dB (twelve titles); at any other dialogue norm Dolby applies the dialnorm gain and ±1 LSB triangular dither, and that is all that differs (five titles, gain within 3·10⁻⁵ dB). Its object mode refuses 89 of 194 library presentations; those decode byte-identical to `truehdd`, as all sixteen fresh titles do. All 47,718 lossless checks pass |
| Object Audio Metadata (ETSI TS 103 420) | done for what real streams carry | 54.7 million payloads of 211 whole tracks (106 TrueHD, 105 E-AC-3 JOC) parse without an error. The fields those tracks do not use (differential positions, gain, size, zones, snap, screen reference, distance, several blocks to a payload) are held by payloads written for the tests ([what whole tracks carry](oamd.md#what-a-library-carries)) |
| Timing model, seamless branches, duplicates | done | eight whole library tracks, 249 timing jumps, 247 of them valid branches and 108 of those with a jump in the output time: every access unit decodes to its frame, the branch unit included, as Reference Player 4.3 gives it on one cut of 513 units around one of them. At a jump that is not a valid branch that player gives 80 samples fewer ([docs/dolby-tools.md](dolby-tools.md#the-length-of-a-truehd-decode-in-the-reference-player)). What Dolby does with a unit this decoder drops as a duplicate was not measured; truehdd 0.7.1 leaves out the branch unit at 84 of the 108 ([docs/truehd.md](truehd.md#seamless-branches)) |
| DAMF writer, Dolby validators, encoder round trip | done | validators exit 0; the encoder produces E-AC-3 JOC and TrueHD Atmos from our sets |
| ADM BWF writer | done | structurally identical to the Dolby converter's own output; semantic fidelity audited against Dolby's converters and the audit's findings closed ([report](audit/adm-remediation-report.md)) |
| E-AC-3 / AC-3 core decoder (ETSI TS 102 366) | done | 19 streams, 3.3 million frames, zero CRC or parse failures; closer to a Dolby decode than FFmpeg is on every channel of the hardest streams, and of two fresh DD+ 5.1 cores once FFmpeg's default dynamic range compression is off (`-drc_scale 0`) |
| JOC objects (ETSI TS 103 420) to DAMF / ADM | done | 380,000 payloads parse to the byte; against the Dolby decoder's own object output, over 127 library tracks, the median object of a track sits at 104.2 dB over the whole band at the median (quartiles 96.2 and 112.4, least 80.5, most 122.7) and at 115.2 dB in the lowest 375 Hz subband, at lag zero. What is left is highest up: 74.1 dB at the median in the band at 12 kHz and 61.4 dB in the band at 18 kHz, which is the 24-bit rounding of the DAMF output against Dolby's 32-bit float, not a difference of the decoders (round 10, `docs/joc.md`). The figures of September 2026 (the worst object of a title at 29.6 to 50.5 dB over twelve titles) are from before the operator on the lowest subband, the clip gain in the downmix and Dolby's dither were measured; the [conformance matrix](audit/conformance-matrix.md) keeps both |
| Object rendering (`decode --render`) | done for TrueHD Atmos and E-AC-3 JOC in 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2, 7.1.4 and 9.1.6. Binaural is a virtual 7.1.4 through the HRIR set that is given | Both codecs passed sealed exams against Dolby's renderer on held-out titles, with the stream's own timing. Two independent scorers agreed on the results of rounds 13 and 14. The TrueHD exam of round 19 in 7.1.4 did not pass with the timing of 0.21.0, `stream`; `player`, measured beside it for information, met its criteria and is the default since. A measurement of `player` of its own on whole films, with limits written first, [did not pass](render.md#the-player-timing-on-whole-films-round-20) in round 20: nearer than `stream` wherever the two differ, but not by the margin asked for. It follows the 32-sample block of one player, Reference Player 4.3 ([docs/render.md](render.md#render-timing)). |
| Enhanced coupling (clause E.3.5.5) | done | no stream of a library carries it, so `oadec eac3-ecpl-inject` makes one; both Dolby decoders accept it (Reference Player 4.3 only where the source carries no Evolution data), and ignore its angle and chaos codes as the default decode here does. A sweep of the amplitude codes is **not met**: in 50 of 128 code and channel pairs the enhanced coupling decode is further from Dolby's than the standard coupling of the same frames, because Dolby decorrelates enhanced coupled channels by an amount that varies with the code and that is not modelled. `--ecpl-spec` decodes the angle and chaos terms as ATSC A/52:2018 prints them, checked against an independent reference and not against Dolby. An encoder that writes it from the lowest sub-band showed two things in the bit allocation that the standard does not print; four of its streams decode clean, 2 879 frames, a median frame within 89 dB of the Dolby decode where each channel codes its own bins |
| Transient pre-noise processing (clause E.3.7) | done | the corrections are where two Dolby decoders have them, to the sample, and fade as theirs do; inside them a stream of Dolby's encoder is 20.9 dB closer to the Dolby decode with the tool than without; FFmpeg applies nothing |
| JOC clip gain (clause 6.3.3.2) | done | the standard defines the value and not its use; a two-level encode shows the encoder divides the downmix by it, and the Dolby object decoder agrees on a title that changes it mid-reel |

The numbers behind the table: [`docs/audit/evidence/`](audit/evidence/),
and the notes of September 2026 in [`docs/evidence/`](evidence/). Format
notes in our own words: [`docs/truehd.md`](truehd.md),
[`docs/oamd.md`](oamd.md), [`docs/eac3.md`](eac3.md),
[`docs/joc.md`](joc.md). Every coding tool the corpus exercises is decoded,
including three nothing else decodes: enhanced coupling, transient pre-noise
processing and the JOC clip gain. One syntax element has a specification for
its only referee: the enhanced-coupling angle and chaos terms, which Dolby's
decoders ignore, are decoded under `--ecpl-spec` and held to a reference
written from the text of A/52:2018 (the rows of enhanced coupling in the
[conformance matrix](audit/conformance-matrix.md), one of them not met).
Delta bit allocation, which no stream examined applies, is tested on frames
written for it, which FFmpeg's decoder and Dolby's read as this one does
([`docs/eac3.md`](eac3.md)).
Design and milestones:
[`docs/superpowers/specs/2026-09-06-oadec-design.md`](superpowers/specs/2026-09-06-oadec-design.md).

## Rendering exams

- [Round 11](render.md#the-exam-of-round-11)
- [TrueHD, round 12](render.md#the-truehd-exam-of-round-12)
- [TrueHD, round 13](render.md#the-truehd-exam-of-round-13)
- [E-AC-3 JOC, round 13](render.md#the-e-ac-3-joc-exam-of-round-13)
- [TrueHD 9.1.6, round 14](render.md#the-truehd-exam-of-round-14)
- [E-AC-3 JOC 9.1.6, round 14](render.md#the-e-ac-3-joc-exam-of-round-14)
- [Binaural, round 18](render.md#the-binaural-exam-of-round-18)
- [TrueHD 7.1.4, round 19 (not passed)](render.md#the-sealed-films-of-round-19)
- [TrueHD 7.1.4, `player` timing on whole films, round 20 (not passed)](render.md#the-player-timing-on-whole-films-round-20)

## More command examples

See the [quick start](../README.md#quick-start) for the first commands to try.

```text
oadec verify  film.thd --require-disc bd          # and fail unless the stream could go on a Blu-ray as it is
oadec verify  film.thd --events progress.jsonl     # follow the run from a script: one JSON record per line
oadec rules   segment.parity                      # what a rule checks, its default severity and its source
oadec au      film.thd --index 1500               # one access unit, field by field, where a finding points
oadec au      film.ec3 --index 1500               # one AC-3/E-AC-3 frame: its fields, blocks and what it breaks
oadec decode  film.thd -p 2 --split-mono -o film.wav   # a mono file of each channel: film.L.wav, film.R.wav, ...
oadec decode  film.thd -p 2 --format w64 -o film.w64   # Wave64 (or caf): 64-bit sizes, for programs without RF64
oadec decode  film.thd -p 2 --start 90 -o cut.wav # from 90 s, at the next major sync
oadec decode  film.thd -p 2 --start 90 --bext -o cut.wav # and a bext chunk saying the sample it starts at
oadec decode  film.thd -p all -o film.wav         # every presentation in one pass: film.p0.wav, film.p1.wav, ...
oadec decode  film.thd -p 2 --on-layout-change split -o film.wav   # a new file where the stream changes
oadec decode  film.ec3 --format damf --on-layout-change split -o film   # a set for each part with objects
oadec decode  film.thd --render binaural --hrir set.wav -o film-hp.wav   # for headphones, through an HRIR set
oadec thd-demux dump.thd -o film.thd --core core.ac3   # a Blu-ray dump with its core inside
oadec compare film.thd -p 2 -r ref.s32            # sample-by-sample against a reference
oadec oamd    film.thd --dump 3                   # the object metadata payloads
oadec emdf    film.ec3                            # EMDF containers of an E-AC-3 stream
oadec emdf    film.thd --dump 1                  # and of a TrueHD access unit, with its Evolution block
oadec compare film.ec3 -r ref.f32                 # against a 32-bit float reference (FFmpeg)
oadec decode  film.ec3 --programme 1 -o p1.wav    # the second programme of an E-AC-3 stream
oadec decode  film.ec3 --programme all -o film.wav   # every programme in one pass: film.g0.wav, film.g1.wav, ...
oadec decode  film.ec3 --ecpl-spec -o film.wav    # enhanced coupling with its angle and chaos terms, as A/52:2018 prints them
oadec decode  film.ec3 --decorrelate -o film.wav  # EXPERIMENTAL: the coupled channels decorrelated
ffmpeg -i film.mkv -map 0:a:0 -c copy -f truehd - | oadec verify -   # a stream from a pipe
ffmpeg -i film.mkv -map 0:a:0 -c copy -f truehd - | oadec decode - --format wav -o - | ffplay -   # decoded as it arrives
```

## Sample outputs, streaming and diagnostics

`film.thd` is a raw TrueHD elementary stream, for example extracted with
mkvextract. A decode to samples writes headerless PCM, WAVE (RF64 past
4 GiB), CAF or Wave64; in the sample format the decode makes (24-bit integers
of TrueHD, 32-bit floats of AC-3, E-AC-3 and a render) or the one
`--sample-format` names; as one file, or a mono file of each channel named by
its label. [`docs/output.md`](output.md) lists every output, its channel
masks, how the mono files are named, the one rule that turns floats into
integers, and which programs were measured to read each. Where a command reads a stream, `-` is standard input, so a track
can go from its container to a verdict without a file in between. A `decode`
to samples (`--format pcm`, `wav`, `caf` or `w64`) reads it once, as it
arrives, except that TrueHD `decode -p all` without `--json` or `--report`
takes standard input into memory whole. `-o -` writes the samples of `pcm`
or `wav` to standard output unit by unit. `info`, `verify`, `emdf` and
`oamd` also read standard input once, as does `au` for TrueHD (17 MiB for a
2.6 GB TrueHD stream). For AC-3 and E-AC-3, `au` takes a file
([`docs/streaming.md`](streaming.md)). `decode --format damf`
and `adm` read it once too, since round 10, holding only what they read ahead
of a TrueHD stream's first payloads. Since round 11, `decode --render` reads
standard input once, as it arrives. `compare` and `eac3-blocks` hold standard
input in memory for as long as they run. Every check `verify` makes, on
TrueHD and on AC-3 and E-AC-3, is a named rule with a default severity and a
source (a public specification, a measurement, or another
implementation), listed in [`docs/conformance-rules.md`](conformance-rules.md);
a finding says where it is (access unit or frame, byte and bit, substream, time), and
for TrueHD the report says which stretch of the programme each fault leaves
untrustworthy and where it is clean again. `--fail-on` moves the threshold of the verdict and
`--max-per-rule` how much is listed; neither changes a count. A command that reads a whole file draws a bar with the
share read, the rate and what is left, and says `done` when it finishes, on
a terminal; piped or redirected it prints neither, so a log or a script sees
exactly what it always did.

### Experimental coupling decorrelation

`decode --decorrelate` is experimental and off by default: it decorrelates the
coupled channels of an E-AC-3 programme in 2/0, 3/2 or 7.1 by a rule whose
structure published patents describe and whose figures were measured on Dolby's
decoder; it is best with the default of `--aht-coupling-fill`, `dolby`. A decode
with it is not claimed to equal Dolby's: on eleven held-out streams the coupled
range stands at 33 to 102 dB against Dolby's decode, where a decode without it
stands at -0,2 to 7,0 ([`docs/eac3.md`](eac3.md)). An AC-3 stream and a programme with
dependent substreams in any other arrangement are decoded as without it; where a
further dependent substream follows the one of 7.1, the core and the 7.1
substream are decorrelated and the further one is not, which was not measured.
The summary and the report say where it was applied and why not elsewhere.

## Object export

The Dolby Encoding Engine accepts the DAMF set directly
as `damf` in `encode_to_atmos_ddp` and as `atmos_mezz` in `encode_to_dthd`.
The Dolby validators require `--dolby-origin-tag` on ADM BWF. The flag
writes the required creator string and is off by default. DAMF needs no tag.

An output that names no warp mode is encoded as warping, which most E-AC-3 Atmos
streams do not declare. The outputs keep the mode the stream declares, and in a
DAMF set its trim configurations (since round 10; `--warp-mode none --trim-mode
none` leaves both out, as 0.12.0 did); of a TrueHD stream, those of its first whole
payload. Where a stream declares none, a
mode can be given, such as the one an E-AC-3 track of the same title reports in
`oadec oamd --json`. The stream's DRC profile, which `oadec emdf` reports, goes on the
encoder's own command line. See [`docs/dolby-tools.md`](dolby-tools.md).

Neither object format can carry everything the stream says. Each run prints
what it reduced, dropped or approximated, one line per class, and
`--loss-report FILE` writes the same ledger as JSON. The run exits 4 when
something is missing at the user's request: `--isf drop` writes a programme
without its intermediate-spatial-format elements (the default refuses such a
programme), and `--adm-allow-non-profile-rate` writes an ADM at a rate other
than the profile's 48 kHz. `--adm-interpolation real` writes the stream's own
ramp lengths instead of the profile's fixed 250 samples; that file is outside
the Dolby profile, says so in its `dbmd` tool string, and cannot carry the
origin tag. Gains on active objects and the object numbering are written the
way Dolby's own converters write them. The policy is in
[`docs/exit-codes.md`](exit-codes.md), the measurements in
[`docs/audit/adm-remediation-report.md`](audit/adm-remediation-report.md).

## How it is verified

Each claim in the status table comes from a repeatable measurement.

- **Built-in checks.** TrueHD carries parity nibbles, CRCs and a lossless
  check word per restart section. `verify` checks the parity and the CRCs. The
  lossless check word needs the samples: a decode compares its own output with
  it, and `verify --decode` does so for every presentation.
- **FFmpeg** decodes presentations 0–2. `oadec compare` decodes on the fly
  and compares every sample of a whole film (`-c:a pcm_s32le`, low byte
  dropped).
- **truehdd** (Apache-2.0) decodes the object presentation. Its CAF output
  and its DAMF metadata are compared sample for sample and event for event.
- **The Dolby tools** on the development machine validate the DAMF and ADM
  outputs and re-encode them. Their conversions are the reference for the ADM
  writer (`tools/adm_diff.py`). The [tool versions](dolby-tools.md#which-tool-versions-stand-behind-the-evidence)
  changed on 2026-11-21. The same Atmos Conversion Tool was used before and
  after the change. Each evidence file records the tools of its date. The
  [round 6 evidence](audit/evidence/round-6-2026-11/) uses the newer tools
  and complements the earlier measurements.
- **The ADM audit toolkit.** `docs/audit/adm/tools` reads DAMF and ADM
  without the writers' help, reconciles every metadata event with every ADM
  block, and checks the Dolby Atmos master ADM profile table by table. The
  2026-09-11 audit judged the writers with it; the remediation kept it as the
  gate. Every writer-level case has an expectation and runs in CI, and every
  audited decode was replayed against its recorded hash.
- **Three decoders.** AC-3 family decoders dither differently by design, so
  E-AC-3 output is judged with `tools/three_way.py`: oadec must sit within
  the distance the Dolby decode and FFmpeg have from each other, channel by
  channel.
- **A library, not a corpus.** `tools/dolby_object_sweep.py` and
  `tools/dolby_truehd_sweep.py` put a question to every Dolby track on the
  machine at once, recording what Dolby's own object decoder does with each and
  every field `info --json` reports about it. `tools/split_fields.py` then asks
  which field, if any, separates two outcomes — and says when the answer is
  what chance would have produced, which on a lopsided set it usually is.
- **Any input.** `crates/oadec-fuzz` holds what must be true of every parser
  and decoder whatever bytes it is given: more than no panic, a stream read
  whole and in pieces gives the same units and two decodes give the same
  samples. A seeded run over the fixtures is part of `cargo test`, and
  libFuzzer runs the same targets every week
  ([`docs/testing-tools.md`](testing-tools.md)).
- **One verdict.** Every command is to judge a stream by the faults `verify`
  finds, and has not always. `crates/oadec-fuzz` changes the streams of the
  repository at random, asks every command about each, and holds the answers
  to the policy of the exit codes; what it turned up is fixed and kept as
  test streams ([`docs/testing-tools.md`](testing-tools.md)).
- **An engine without a command line.** `crates/oadec-engine` is what reads,
  checks and decodes a stream, and nothing in it parses an argument; what it
  reports goes to the writers it is handed
  ([one exception](testing-tools.md#the-commands-as-calls)). `oadec-cli` is one
  caller of it. Five calls at its root, `probe`,
  `verify`, `decode`, `decode_objects` and `metadata`, have one shape
  whatever the stream, and an error that says which kind of thing went wrong.
- **Without a process.** `oadec_engine::api` is the commands as calls: a test
  hands a stream over, in a file or in memory, and gets back the report the
  command prints and the verdict it exits with, from the code that gives
  them on the command line, with nothing printed. The tests hold every call
  to its command ([`docs/testing-tools.md`](testing-tools.md)).
- **Cost.** `tools/bench.py` measures the wall time, the processor time and
  the memory of every command from outside the process, with FFmpeg and
  truehdd on the same streams for scale. The baseline and what it says are in
  [`docs/performance.md`](performance.md).
- **Syntax no material carries.** `crates/oadec-synth` writes TrueHD and MLP
  streams from recipes, of one to three substreams, with samples that are
  known before any decoder reads them, and `tools/synth_accept.py` takes a
  stream as a reference only when two decoders from outside this repository
  give those samples back, for each of its presentations. The written streams
  show what no real stream can: what a filter is predicted from right after a
  restart header, where FFmpeg's decoder stands alone, and what a matrix does
  with a bypassed bit over a quantiser step, where Dolby's decoder parts from
  the two public ones and this decoder follows Dolby's
  ([`docs/truehd.md`](truehd.md)). It writes AC-3 frames as well, for
  delta bit allocation, which no stream examined applies: FFmpeg's decoder
  and Dolby's give the samples of all eight, and seven more streams show
  what each decoder does where the standard forbids a thing or says it twice
  ([`docs/eac3.md`](eac3.md)).

The real-media suite is opt-in. Point `OADEC_MEDIA` at a work directory
that holds the streams and references and run:

```text
cargo test --release -p oadec-cli --test real -- --ignored
```

Every check that needs the corpus -- that suite, the same suite without
the corpus, the TrueHD bit-exactness gates, the object gate, the
corruption replays and the ADM stages -- runs in one command with one
verdict:

```text
tools/media_regression.sh /path/to/work-directory
```

It prints an exit code per step and fails if any step failed. A step that
could not run, because the Python environment of the ADM audit is not in
the work directory, is not a pass: the run ends with exit code 3 and names
it. CI cannot run it: the corpus is licensed material, tens of gigabytes of
it, and no public runner may hold it.

The ADM writer is checked in three layers that do not stand in for one
another. The audit toolkit's own tests (`docs/audit/adm/tools/selftest`)
run in CI and need nothing but Python. The writer harness
(`docs/audit/adm/harness`, driven by
`docs/audit/adm-remediation/tools/run_remediation.py --stage harness`) runs
in CI without Dolby's tools and without media, and again in the command
above. What reads real streams, Dolby's converters and a renderer (the
other stages of that driver, and the ADM gate of the media suite) runs
only by hand, on the machine that holds them.

Those tests are `#[ignore]`d, so a plain `cargo test` never touches the media.
Asking for `--ignored` without setting `OADEC_MEDIA` fails: a conformance suite
that cannot reach its material must say so rather than report a pass.

## What it does not do

No dynamic range control, no dialogue normalisation, no downmixing of a
channel presentation and no encoding. Rendering the objects to speaker layouts
(`decode --render`) renders points, beds, gains and ramps only, to
loudspeakers or, through a set of head-related impulse responses the user
provides, to headphones. With both TrueHD Atmos and E-AC-3 JOC, 2.0, 5.1,
5.1.2, 5.1.4, 7.1, 7.1.2, 7.1.4 and 9.1.6 passed exams against Dolby's renderer
on held-out titles. A later TrueHD exam in 7.1.4 [did not
pass](render.md#the-sealed-films-of-round-19) with the render timing of 0.21.0,
and the default has changed since. The new default [did not
pass](render.md#the-player-timing-on-whole-films-round-20) a measurement of its
own in round 20 either. The 9.1.6 exams had no title with a full channel bed. Such
beds were examined later on synthetic streams, not films, and passed within 0.006 dB. A bed set
that was not measured is reported by the render where the stream asks to
distribute it ([bed channel distribution](render.md#bed-channel-distribution)).
Binaural
is a virtual 7.1.4 through the set the user gives, and not a copy of Dolby's
headphone sound ([docs/render.md](render.md)). Every other output is the decoded
program as the stream carries it. Encoding to TrueHD or E-AC-3 is left to
the licensed encoders, whose metadata protection keys are not public.

## Sources and provenance

GPL-3.0-only. The code was written from the public specifications (ETSI
TS 102 366, ETSI TS 103 420, ITU-R BS.2076, EBU Tech 3285, the Dolby Atmos
master ADM profile) and from format facts established by reading other
public decoders, which are cited in `docs/` and used as test oracles; no
code was copied from them. The renderer is written from ETSI TS 103 448 and
ITU-R BS.2127 besides. Where the text is silent, or Dolby's output was measured
to differ from it, some rules of the renderer, the JOC decoder and the options
named after Dolby are from measurements of that output, and `docs/` says
which. One 256-entry noise table that is part of the
format appears identically in FFmpeg and truehdd and is carried here as
format data.

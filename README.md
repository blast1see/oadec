# oadec

Object-audio decoder engine for **Dolby TrueHD with Dolby Atmos** and
**E-AC-3 JOC** (Dolby Digital Plus with Dolby Atmos), written from scratch in
Rust and verified against independent decoders on whole films.

`oadec` decodes the four presentations of a TrueHD stream, including the
16-channel object presentation, together with the Object Audio Metadata
carried in the stream, and writes the result as a **DAMF** master set
(`.atmos`, `.atmos.metadata`, `.atmos.audio`) or an **ADM BWF** file. Those
are the two formats a licensed Dolby encoder consumes, so a Blu-ray TrueHD
Atmos track can become an E-AC-3 Atmos track without losing the objects.

## Status

| Milestone | State | Evidence |
|---|---|---|
| TrueHD framing, major sync, `info`, `verify` | done | six films, every integrity counter zero |
| Substream syntax (restart/block headers, matrices, filters, Huffman) | done | 24 million segments, zero parity or CRC failures |
| Presentations 0–2 (2 / 6 / 8 channels) | done | **bit-exact** with FFmpeg over six whole films |
| DVD-Audio (MLP, the FBB syntax) | done | the 96 kHz six-channel stream Meridian's own encoder wrote decodes identical to FFmpeg on every channel, five of them identical to their source files over 30 s; FFmpeg's FATE sample and four FFmpeg-written fixtures identical too ([docs/truehd.md](docs/truehd.md#fbb-dvd-audio)) |
| Presentation 3 (16-channel objects, restart sync `0x31EC`) | done | **bit-exact with the Dolby decoder's own object output** on every presentation it opens at a dialogue normalisation of −31 dB (twelve titles); at any other dialogue norm Dolby applies the dialnorm gain and ±1 LSB triangular dither, and that is all that differs (five titles, gain within 3·10⁻⁵ dB). Its object mode refuses 89 of 194 library presentations; those decode byte-identical to `truehdd`, as all sixteen fresh titles do. All 47,718 lossless checks pass |
| Object Audio Metadata (ETSI TS 103 420) | done | 1,344,146 payloads, zero parse errors |
| Timing model, seamless branches, duplicates | done | eight whole library tracks, 249 timing jumps, 247 of them valid branches and 108 of those with a jump in the output time: every access unit decodes to its frame, the branch unit included, as the Dolby decoder gives it on a cut around one of them; truehdd 0.7.1 leaves out the branch unit at 84 of the 108 ([docs/truehd.md](docs/truehd.md#seamless-branches)) |
| DAMF writer, Dolby validators, encoder round trip | done | validators exit 0; the encoder produces E-AC-3 JOC and TrueHD Atmos from our sets |
| ADM BWF writer | done | structurally identical to the Dolby converter's own output; semantic fidelity audited against Dolby's converters and the audit's findings closed ([report](docs/audit/adm-remediation-report.md)) |
| Object rendering (`decode --render`) | seven speaker layouts verified for TrueHD Atmos and E-AC-3 JOC. 9.1.6 and binaural remain experimental | 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2 and 7.1.4 passed held-out exams. Round 13 recorded 36/36 windows in each of five newly verified [TrueHD Atmos layouts](docs/render.md#the-truehd-exam-of-round-13) and 20/20 in each of four newly verified [E-AC-3 JOC layouts](docs/render.md#the-e-ac-3-joc-exam-of-round-13). 9.1.6 passed 28/36 and 15/20, respectively |
| E-AC-3 / AC-3 core decoder (ETSI TS 102 366) | done | 19 streams, 3.3 million frames, zero CRC or parse failures; closer to a Dolby decode than FFmpeg is on every channel of the hardest streams, and of two fresh DD+ 5.1 cores once FFmpeg's default dynamic range compression is off (`-drc_scale 0`) |
| JOC objects (ETSI TS 103 420) to DAMF / ADM | done | 380,000 payloads parse to the byte; against the Dolby decoder's own object output, over 127 library tracks, the median object of a track sits at 104.2 dB over the whole band at the median (quartiles 96.2 and 112.4, least 80.5, most 122.7) and at 115.2 dB in the lowest 375 Hz subband, at lag zero. What is left is highest up: 74.1 dB at the median in the band at 12 kHz and 61.4 dB in the band at 18 kHz, which is the 24-bit rounding of the DAMF output against Dolby's 32-bit float, not a difference of the decoders (round 10, `docs/joc.md`). The figures of September 2026 (the worst object of a title at 29.6 to 50.5 dB over twelve titles) are from before the operator on the lowest subband, the clip gain in the downmix and Dolby's dither were measured; the [conformance matrix](docs/audit/conformance-matrix.md) keeps both |
| Enhanced coupling (clause E.3.5.5) | done | no stream of a library carries it, so `oadec eac3-ecpl-inject` makes one; both Dolby decoders accept it, and ignore its angle and chaos codes as the default decode here does. A sweep of the amplitude codes is **not met**: in 50 of 128 code and channel pairs the enhanced coupling decode is further from Dolby's than the standard coupling of the same frames, because Dolby decorrelates enhanced coupled channels by an amount that varies with the code and that is not modelled. `--ecpl-spec` decodes the angle and chaos terms as ATSC A/52:2018 prints them, checked against an independent reference and not against Dolby. An encoder that writes it from the lowest sub-band showed two things in the bit allocation that the standard does not print; four of its streams decode clean, 2 879 frames, a median frame within 89 dB of the Dolby decode where each channel codes its own bins |
| Transient pre-noise processing (clause E.3.7) | done | the corrections are where two Dolby decoders have them, to the sample, and fade as theirs do; inside them a stream of Dolby's encoder is 20.9 dB closer to the Dolby decode with the tool than without; FFmpeg applies nothing |
| JOC clip gain (clause 6.3.3.2) | done | the standard defines the value and not its use; a two-level encode shows the encoder divides the downmix by it, and the Dolby object decoder agrees on a title that changes it mid-reel |

The numbers behind the table: [`docs/audit/evidence/`](docs/audit/evidence/),
and the notes of September 2026 in [`docs/evidence/`](docs/evidence/). Format
notes in our own words: [`docs/truehd.md`](docs/truehd.md),
[`docs/oamd.md`](docs/oamd.md), [`docs/eac3.md`](docs/eac3.md),
[`docs/joc.md`](docs/joc.md). Every coding tool the corpus exercises is decoded,
including three nothing else decodes: enhanced coupling, transient pre-noise
processing and the JOC clip gain. One syntax element has a specification for
its only referee: the enhanced-coupling angle and chaos terms, which Dolby's
decoders ignore, are decoded under `--ecpl-spec` and held to a reference
written from the text of A/52:2018 (the rows of enhanced coupling in the
[conformance matrix](docs/audit/conformance-matrix.md), one of them not met).
Delta bit allocation, which no stream examined applies, is tested on frames
written for it, which FFmpeg's decoder and Dolby's read as this one does
([`docs/eac3.md`](docs/eac3.md)).
Design and milestones:
[`docs/superpowers/specs/2026-09-06-oadec-design.md`](docs/superpowers/specs/2026-09-06-oadec-design.md).

## Downloads

Download the archive for your platform and its matching `.sha256` file from
the repository's Releases page.

| Platform | Archive |
|---|---|
| Windows x64 | `oadec-vX.Y.Z-windows-x64.zip` |
| Linux x64 | `oadec-vX.Y.Z-linux-x64.tar.gz` |
| Linux arm64 | `oadec-vX.Y.Z-linux-arm64.tar.gz` |
| macOS arm64 (Apple silicon) | `oadec-vX.Y.Z-macos-arm64.tar.gz` |

The arm64 archives are **experimental**. Testing has been limited to CI. The
macOS build has yet to be tested on physical Mac hardware, and the 127-stream
compatibility suite has yet to run on either arm64 platform.

The macOS executable has no Developer ID signature or notarization. Verify
the download against its SHA-256 file. If Gatekeeper blocks `oadec`, run
`xattr -d com.apple.quarantine oadec` in the extracted directory, or select
**Open Anyway** in **System Settings → Privacy & Security** after trying to
run it.

## Quick start

```text
cargo build --release
oadec info    film.thd                            # what the stream declares
oadec verify  film.thd                            # every integrity rule; exit 7 on failure (docs/exit-codes.md)
oadec verify  film.thd --json                     # the same, with each finding, its place and the damage regions
oadec verify  film.thd --require-disc bd          # and fail unless the stream could go on a Blu-ray as it is
oadec rules   segment.parity                      # what a rule checks, its default severity and its source
oadec au      film.thd --index 1500               # one access unit, field by field, where a finding points
oadec au      film.ec3 --index 1500               # one AC-3/E-AC-3 frame: its fields, blocks and what it breaks
oadec decode  film.thd -p 2 -o film-7.1.wav       # a channel presentation as WAVE; damage becomes silence in place
oadec decode  film.thd -p 2 --split-mono -o film.wav   # a mono file of each channel: film.L.wav, film.R.wav, ...
oadec decode  film.ec3 --sample-format s24 -o film.wav # 24-bit integers instead of the decode's floats
oadec decode  film.thd -p 2 --format w64 -o film.w64   # Wave64 (or caf): 64-bit sizes, for programs without RF64
oadec decode  film.thd -p 2 --start 90 -o cut.wav # from 90 s, at the next major sync
oadec decode  film.thd -p 2 --start 90 --bext -o cut.wav # and a bext chunk saying the sample it starts at
oadec decode  film.thd -p all -o film.wav         # every presentation in one pass: film.p0.wav, film.p1.wav, ...
oadec decode  film.thd -p 2 --on-layout-change split -o film.wav   # a new file where the stream changes
oadec decode  film.thd --format damf -o out/film  # objects + metadata as a DAMF set
oadec decode  film.thd --format adm  -o out/film  # objects + metadata as ADM BWF
oadec decode  film.thd --render 7.1.4 -o film-714.wav   # TrueHD objects rendered to 7.1.4 as they are decoded
oadec decode  film.thd --render binaural --hrir set.wav -o film-hp.wav   # EXPERIMENTAL: for headphones, through an HRIR set
oadec decode  film.ec3 --render 5.1 -o film-51.wav     # JOC objects rendered to 5.1 as they are decoded
oadec thd-demux dump.thd -o film.thd --core core.ac3   # a Blu-ray dump with its core inside
oadec compare film.thd -p 2 -r ref.s32            # sample-by-sample against a reference
oadec oamd    film.thd --dump 3                   # the object metadata payloads
oadec emdf    film.ec3                            # EMDF containers of an E-AC-3 stream
oadec emdf    film.thd --dump 1                  # and of a TrueHD access unit, with its Evolution block
oadec info    film.ec3                            # E-AC-3: frames, coding tools, JOC statistics
oadec decode  film.ec3 --format damf -o out/film  # JOC objects + metadata as a DAMF set
oadec compare film.ec3 -r ref.f32                 # against a 32-bit float reference (FFmpeg)
oadec decode  film.ec3 --programme 1 -o p1.wav    # the second programme of an E-AC-3 stream
oadec decode  film.ec3 --programme all -o film.wav   # every programme in one pass: film.g0.wav, film.g1.wav, ...
oadec decode  film.ec3 --ecpl-spec -o film.wav    # enhanced coupling with its angle and chaos terms, as A/52:2018 prints them
oadec decode  film.ec3 --decorrelate -o film.wav  # EXPERIMENTAL: the coupled channels decorrelated
ffmpeg -i film.mkv -map 0:a:0 -c copy -f truehd - | oadec verify -   # a stream from a pipe
ffmpeg -i film.mkv -map 0:a:0 -c copy -f truehd - | oadec decode - --format wav -o - | ffplay -   # decoded as it arrives
```

`film.thd` is a raw TrueHD elementary stream, for example extracted with
mkvextract. A decode to samples writes headerless PCM, WAVE (RF64 past
4 GiB), CAF or Wave64; in the sample format the decode makes (24-bit integers
of TrueHD, 32-bit floats of AC-3, E-AC-3 and a render) or the one
`--sample-format` names; as one file, or a mono file of each channel named by
its label. [`docs/output.md`](docs/output.md) lists every output, its channel
masks, how the mono files are named, the one rule that turns floats into
integers, and which programs were measured to read each. Where a command reads a stream, `-` is standard input, so a track
can go from its container to a verdict without a file in between. A `decode`
to samples (`--format pcm`, `wav`, `caf` or `w64`) reads it once, as it
arrives, except that TrueHD `decode -p all` without `--json` or `--report`
takes standard input into memory whole. `-o -` writes the samples of `pcm`
or `wav` to standard output unit by unit. `info`, `verify`, `emdf` and
`oamd` also read standard input once, as does `au` for TrueHD (17 MiB for a
2.6 GB TrueHD stream). For AC-3 and E-AC-3, `au` takes a file
([`docs/streaming.md`](docs/streaming.md)). `decode --format damf`
and `adm` read it once too, since round 10, holding only what they read ahead
of a TrueHD stream's first payloads. Since round 11, `decode --render` reads
standard input once, as it arrives. `compare` and `eac3-blocks` hold standard
input in memory for as long as they run. Every check `verify` makes, on
TrueHD and on AC-3 and E-AC-3, is a named rule with a default severity and a
source (a public specification, a measurement, or another
implementation), listed in [`docs/conformance-rules.md`](docs/conformance-rules.md);
a finding says where it is (access unit or frame, byte and bit, substream, time), and
for TrueHD the report says which stretch of the programme each fault leaves
untrustworthy and where it is clean again. `--fail-on` moves the threshold of the verdict and
`--max-per-rule` how much is listed; neither changes a count. A command that reads a whole file draws a bar with the
share read, the rate and what is left, and says `done` when it finishes, on
a terminal; piped or redirected it prints neither, so a log or a script sees
exactly what it always did. The DAMF set can be handed to the Dolby Encoding Engine as it
is (`encode_to_atmos_ddp` takes it as `damf`, `encode_to_dthd` as
`atmos_mezz`). The ADM file passes the Dolby validators only with
`--dolby-origin-tag`, which writes the creator string they insist on; the
flag is off by default and the DAMF output needs no such marker.

`decode --decorrelate` is experimental and off by default: it decorrelates the
coupled channels of an E-AC-3 programme in 2/0, 3/2 or 7.1 by a rule whose
structure published patents describe and whose figures were measured on Dolby's
decoder; it is best with the default of `--aht-coupling-fill`, `dolby`. A decode
with it is not claimed to equal Dolby's: on eleven held-out streams the coupled
range stands at 33 to 102 dB against Dolby's decode, where a decode without it
stands at -0,2 to 7,0 ([`docs/eac3.md`](docs/eac3.md)). An AC-3 stream and a programme with
dependent substreams in any other arrangement are decoded as without it; where a
further dependent substream follows the one of 7.1, the core and the 7.1
substream are decorrelated and the further one is not, which was not measured.
The summary and the report say where it was applied and why not elsewhere.

An output that names no warp mode is encoded as warping, which most E-AC-3 Atmos
streams do not declare. The outputs keep the mode the stream declares, and in a
DAMF set its trim configurations (since round 10; `--warp-mode none --trim-mode
none` writes what 0.12.0 wrote); of a TrueHD stream, those of its first whole
payload. Where a stream declares none, a
mode can be given, such as the one an E-AC-3 track of the same title reports in
`oadec oamd --json`. The stream's DRC profile, which `oadec emdf` reports, goes on the
encoder's own command line. See [`docs/dolby-tools.md`](docs/dolby-tools.md).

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
[`docs/exit-codes.md`](docs/exit-codes.md), the measurements in
[`docs/audit/adm-remediation-report.md`](docs/audit/adm-remediation-report.md).

## How it is verified

Nothing is trusted because it looks right. Every claim in the status table
comes from a measurement that can be repeated:

- **Built-in checks.** TrueHD carries parity nibbles, CRCs and a lossless
  check word per restart section. `verify` reports every one of them and the
  decoder compares its own output with the lossless check word.
- **FFmpeg** decodes presentations 0–2. `oadec compare` decodes on the fly
  and compares every sample of a whole film (`-c:a pcm_s32le`, low byte
  dropped).
- **truehdd** (Apache-2.0) decodes the object presentation. Its CAF output
  and its DAMF metadata are compared sample for sample and event for event.
- **The Dolby tools** on the development machine validate the DAMF and ADM
  outputs and re-encode them. Their own conversions are the reference the ADM
  writer is diffed against (`tools/adm_diff.py`). Which versions depends on
  the date: up to 2026-11-21 Encoding Engine 5.2.1 and 5.7.2, Reference
  Player 3.2.0 and the Atmos Conversion Tool; since then Dolby Media Encoder
  4.0 (Encoding Engine 6.5.4), Reference Player 4.3 and the same Encoding
  Engine 5.2.1 and Conversion Tool. A measurement is of the tools of its
  date, and each evidence file says which; the measurements taken with the
  newer tools are in `docs/audit/evidence/round-6-2026-11/` and do not
  replace the older ones (`docs/dolby-tools.md`).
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
  ([`docs/testing-tools.md`](docs/testing-tools.md)).
- **One verdict.** Every command is to judge a stream by the faults `verify`
  finds, and has not always. `crates/oadec-fuzz` changes the streams of the
  repository at random, asks every command about each, and holds the answers
  to the policy of the exit codes; what it turned up is fixed and kept as
  test streams ([`docs/testing-tools.md`](docs/testing-tools.md)).
- **An engine without a command line.** `crates/oadec-engine` is what reads,
  checks and decodes a stream, and nothing in it parses an argument or
  prints: `oadec-cli` is one caller of it. Five calls at its root, `probe`,
  `verify`, `decode`, `decode_objects` and `metadata`, have one shape
  whatever the stream, and an error that says which kind of thing went wrong.
- **Without a process.** `oadec_engine::api` is the commands as calls: a test
  hands a stream over, in a file or in memory, and gets back the report the
  command prints and the verdict it exits with, from the code that gives
  them on the command line, with nothing printed. The tests hold every call
  to its command ([`docs/testing-tools.md`](docs/testing-tools.md)).
- **Cost.** `tools/bench.py` measures the wall time, the processor time and
  the memory of every command from outside the process, with FFmpeg and
  truehdd on the same streams for scale. The baseline and what it says are in
  [`docs/performance.md`](docs/performance.md).
- **Syntax no material carries.** `crates/oadec-synth` writes TrueHD and MLP
  streams from recipes, of one to three substreams, with samples that are
  known before any decoder reads them, and `tools/synth_accept.py` takes a
  stream as a reference only when two decoders from outside this repository
  give those samples back, for each of its presentations. The written streams
  show what no real stream can: what a filter is predicted from right after a
  restart header, where FFmpeg's decoder stands alone, and what a matrix does
  with a bypassed bit over a quantiser step, where Dolby's decoder parts from
  the two public ones and this decoder follows Dolby's
  ([`docs/truehd.md`](docs/truehd.md)). It writes AC-3 frames as well, for
  delta bit allocation, which no stream examined applies: FFmpeg's decoder
  and Dolby's give the samples of all eight, and seven more streams show
  what each decoder does where the standard forbids a thing or says it twice
  ([`docs/eac3.md`](docs/eac3.md)).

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
5.1.2, 5.1.4, 7.1, 7.1.2 and 7.1.4 passed exams against Dolby's renderer on
held-out titles. 9.1.6 and binaural remain experimental
([docs/render.md](docs/render.md)). Every other output is the decoded
program as the stream carries it. Encoding to TrueHD or E-AC-3 is left to
the licensed encoders, whose metadata protection keys are not public.

## Licence and provenance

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
format data. No Dolby binaries, templates, keys, licence files or media are
part of this repository. See [CONTRIBUTING.md](CONTRIBUTING.md) for the
rules that keep it that way.

`oadec` is an independent project, not affiliated with or endorsed by Dolby
Laboratories. Dolby, Dolby Atmos, Dolby TrueHD and Dolby Digital Plus are
trademarks of Dolby Laboratories.

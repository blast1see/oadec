# oadec

Object-audio decoder engine for **Dolby TrueHD with Dolby Atmos** and
**E-AC-3 JOC** (Dolby Digital Plus with Dolby Atmos). It is written from
scratch in Rust and verified against independent decoders on whole films.

Decode TrueHD channel presentations to samples, render TrueHD or JOC objects
to speakers, or export objects and their metadata as **DAMF** or **ADM BWF**.
A DAMF set contains `.atmos`, `.atmos.metadata` and `.atmos.audio` files.
Licensed Dolby encoders accept both master formats, so a Blu-ray TrueHD Atmos
track can become an E-AC-3 Atmos track without losing its objects.

## Downloads

Download the archive for your platform and its matching `.sha256` file from
the repository's [Releases page](https://github.com/blast1see/oadec/releases).

| Platform | Archive |
|---|---|
| Windows x64 | `oadec-vX.Y.Z-windows-x64.zip` |
| Linux x64 | `oadec-vX.Y.Z-linux-x64.tar.gz` |
| Linux arm64 | `oadec-vX.Y.Z-linux-arm64.tar.gz` |
| macOS arm64 (Apple silicon) | `oadec-vX.Y.Z-macos-arm64.tar.gz` |

The arm64 archives are **experimental**. Testing has been limited to CI. The
macOS build has yet to be tested on physical Mac hardware, and the 127-stream
compatibility suite has yet to run on either arm64 platform.

The Linux executables of 0.16.0 need glibc 2.34 or newer.

The macOS executable has no Developer ID signature or notarization. Verify
the download against its SHA-256 file. If Gatekeeper blocks `oadec`, run
`xattr -d com.apple.quarantine oadec` in the extracted directory, or select
**Open Anyway** in **System Settings → Privacy & Security** after trying to
run it.

## Quick start

To build from source, run `cargo build --release`.
Run the examples with `oadec` on your path.

The examples use raw elementary streams. Extract a TrueHD track as `film.thd`,
for example with mkvextract. Use `film.ec3` for an E-AC-3 track.

Inspect the stream and check its integrity. Add `--json` to list findings
with their locations and damage regions. Exit code 7 signals a failed
integrity check. For E-AC-3, `info` reports frames, coding tools and JOC
statistics. See [exit codes](docs/exit-codes.md).

```text
oadec info film.thd
oadec verify film.thd
oadec verify film.thd --json
oadec info film.ec3
```

Decode a TrueHD 7.1 presentation to WAVE or write 24-bit integers from E-AC-3.
TrueHD damage becomes silence in place. See [sample outputs](docs/output.md)
for the supported containers, sample formats and mono file output.

```text
oadec decode film.thd -p 2 -o film-7.1.wav
oadec decode film.ec3 --sample-format s24 -o film.wav
```

Export an object master. See [object export and its
limits](docs/status.md#object-export) for encoder inputs and the loss report.

```text
oadec decode film.thd --format damf -o out/film
oadec decode film.thd --format adm -o out/film
oadec decode film.ec3 --format damf -o out/film-joc
```

Render objects to speakers. See [rendering](docs/render.md) for layouts
and the experimental headphone output.

```text
oadec decode film.thd --render 7.1.4 -o film-714.wav
oadec decode film.ec3 --render 5.1 -o film-51.wav
```

Write only the object metadata of a DAMF set, without decoding audio. Follow
progress from a script with `--events`, one JSON record per line. See
[metadata only](docs/output.md#damf-metadata-only) and
[events and reports](docs/streaming.md#machine-readable-progress-and-delivery-reports).

```text
oadec decode film.thd -p 3 --format damf --metadata-only -o out/film
oadec verify film.thd --events progress.jsonl
```

See [more command examples](docs/status.md#more-command-examples) for
diagnostics, metadata, programme selection and pipes.

## Status

| Feature | State |
|---|---|
| TrueHD and DVD-Audio MLP | Done. TrueHD decodes all four presentations, including the 16-channel object presentation. |
| AC-3 and E-AC-3 core | Done, including enhanced coupling and transient pre-noise processing. |
| Object audio and metadata | TrueHD Atmos and E-AC-3 JOC export to DAMF and ADM BWF. |
| Object rendering | Done for both codecs in 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2 and 7.1.4. 9.1.6 and binaural remain experimental. |

## How it is verified

TrueHD presentations 0–2 have been checked bit for bit against FFmpeg.
The object presentation has been checked against Dolby's object decoder
and truehdd. Both codecs passed held-out rendering exams for the layouts
marked done above. See the [full status table](docs/status.md#status),
[verification suite](docs/status.md#how-it-is-verified) and
[rendering exams](docs/status.md#rendering-exams).

## What it does not do

No dynamic range control, dialogue normalisation, channel-presentation
downmixing or encoding. The renderer handles points, beds, gains and ramps.
Binaural rendering needs a user-supplied set of head-related impulse responses.
See [the full limits](docs/status.md#what-it-does-not-do).

## Documentation

A release archive holds only this file, the licence and the changelog. The
documents below are in `docs/` of the [repository](https://github.com/blast1see/oadec).

- [Status and verification](docs/status.md)
- [Sample outputs](docs/output.md), [streaming](docs/streaming.md) and [rendering](docs/render.md)
- [Conformance rules](docs/conformance-rules.md) and [exit codes](docs/exit-codes.md)
- Format notes for [TrueHD](docs/truehd.md), [object metadata](docs/oamd.md), [E-AC-3](docs/eac3.md) and [JOC](docs/joc.md)
- [Dolby tool usage](docs/dolby-tools.md) and the [conformance matrix](docs/audit/conformance-matrix.md)
- [Testing tools](docs/testing-tools.md) and [performance](docs/performance.md)

## Licence and provenance

[GPL-3.0-only](LICENSE). The code was written from public specifications,
published format facts and measurements. See [sources and
provenance](docs/status.md#sources-and-provenance) for the standards and
the decoder references. No Dolby binaries, templates, keys, licence files
or media are part of this repository. See [CONTRIBUTING.md](CONTRIBUTING.md).

`oadec` is an independent project, not affiliated with or endorsed by Dolby
Laboratories. Dolby, Dolby Atmos, Dolby TrueHD and Dolby Digital Plus are
trademarks of Dolby Laboratories.

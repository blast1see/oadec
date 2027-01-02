# oadec

`oadec` is a command-line decoder for Dolby Atmos audio tracks: **Dolby TrueHD
with Dolby Atmos** and **E-AC-3 JOC** (Dolby Digital Plus with Dolby Atmos).
It is written from scratch in Rust and verified against independent decoders
on whole films.

Give it one audio track. It can:

- **check** the track and report what it contains;
- **decode** a channel mix to WAVE, for example the 7.1 mix of a TrueHD track;
- **render** the Atmos objects to a speaker layout from 2.0 to 9.1.6;
- **export** the objects and their metadata as a **DAMF** set or an **ADM BWF**
  file. A licensed Dolby encoder can turn such a master into an E-AC-3 Atmos
  track. This is how a Blu-ray TrueHD Atmos track becomes E-AC-3 Atmos.

`oadec` does not encode. It reads raw audio tracks and the audio tracks of
Matroska ([MKV](docs/matroska.md)) and [MP4](docs/mp4.md) files. Tracks without
Atmos (TrueHD, DVD-Audio MLP, AC-3 and E-AC-3) can be checked and decoded too.

## Downloads

Download the archive for your platform and its matching `.sha256` file from
the repository's [Releases page](https://github.com/blast1see/oadec/releases).

| Platform | Archive |
|---|---|
| Windows x64 | `oadec-vX.Y.Z-windows-x64.zip` |
| Linux x64 | `oadec-vX.Y.Z-linux-x64.tar.gz` |
| Linux arm64 | `oadec-vX.Y.Z-linux-arm64.tar.gz` |
| macOS arm64 (Apple silicon) | `oadec-vX.Y.Z-macos-arm64.tar.gz` |

CI builds the arm64 programs and runs the test suite on both platforms. The
macOS build has not been run on physical Mac hardware.

The Linux executables of 0.24.1 need glibc 2.34 or newer.

The macOS executable has no Developer ID signature or notarization. Verify
the download against its SHA-256 file. If Gatekeeper blocks `oadec`, run
`xattr -d com.apple.quarantine oadec` in the extracted directory, or select
**Open Anyway** in **System Settings → Privacy & Security** after trying to
run it.

To build from source instead, run `cargo build --release`. The program is
then in `target/release`.

On GitHub, this file describes the main branch, which can be ahead of the
latest release. The [changelog](CHANGELOG.md) says what each release contains.

## Quick start

Extract the archive and open a terminal in its folder. In the examples, write
`.\oadec.exe` in PowerShell or `./oadec` on Linux and macOS, unless the program
is on your PATH.

**1. Find the audio track.** `oadec` reads the track out of an MKV or MP4 file
itself: `oadec info film.mkv --tracks` lists what there is, and every command
below takes `film.mkv` in place of `film.thd`, with `--track N` where the file
has more than one track to choose from. To keep the track as a file of its own,
list the tracks with MKVToolNix, then extract the audio track by its ID (here
1):

```text
mkvmerge -i film.mkv
mkvextract film.mkv tracks 1:film.thd
```

In the examples, `film.thd` is a TrueHD track and `film.ec3` an E-AC-3 track.

**2. Look at the track.**

```text
oadec info film.thd
oadec verify film.thd
oadec verify film.thd --json
oadec info film.ec3
```

`info` shows whether the track has Atmos objects, which rendering and export
need. For TrueHD, look for presentation 3 in the `Presentations` list. For
E-AC-3, look at the `JOC extension` line. `verify` checks the integrity of the
stream. Exit code 7 means that a check failed; `--json` lists the findings
with their locations and damage regions. See [exit codes](docs/exit-codes.md).

A damaged TrueHD stream still decodes, with silence in place of the audio that
cannot be read. Where part of the file is missing, or a gap cannot be measured,
the output is shorter. What follows a missing part can decode to a loud burst;
a burst that is found is muted, and the run says where (`--on-burst keep` writes it). See
[damaged access units](docs/truehd.md#damaged-access-units).

A damaged E-AC-3 stream decodes too. A damaged frame fades to silence and keeps
its place, so the sound after it stays in time. The exception is a long run of
very short damaged frames: the silence for them has a limit, and past it what
follows comes earlier. Where the stream does not prove that a frame was there,
its bytes are skipped and the output is shorter. See [frames with a failed
CRC](docs/eac3.md#a-frame-with-a-failed-crc) and [frames whose header does not
read](docs/eac3.md#a-syncframe-whose-header-does-not-read).

The report names the places where frames or access units are missing. With
`--fill-missing`, `decode` writes silence there, where the stream proves how
long the place is, so that the sound after it stays in time. A decode
that could not go on to the end keeps what it has under a name with `.partial`
in it, such as `film.partial.wav`. See [when output files
open](docs/output.md#when-output-files-open).

An E-AC-3 track can turn from Atmos to plain channels part way, or begin with
plain channels. `--render` plays the channels, and the objects where they are.
A DAMF or ADM output ends where the objects end, under a `.partial` name, and
is silent ahead of objects that begin late; either way the run exits 7. With
`--on-layout-change split`, each part with objects gets a set of its own. See
[where the objects end](docs/joc.md#where-the-objects-end).

**3. Write an output.**

Decode a channel mix to WAVE. On a TrueHD track, `-p` chooses the mix. The
`Presentations` list of `info` shows what each number holds; 2 is the 7.1 mix
when the track has one. E-AC-3 decodes to 32-bit floats, and
`--sample-format s24` writes 24-bit integers instead. See [sample
outputs](docs/output.md) for the supported containers, sample formats and mono
file output.

```text
oadec decode film.thd -p 2 -o film-7.1.wav
oadec decode film.ec3 --sample-format s24 -o film.wav
```

Render the objects to speakers. See [rendering](docs/render.md) for layouts
and the headphone output.

```text
oadec decode film.thd --render 7.1.4 -o film-714.wav
oadec decode film.ec3 --render 5.1 -o film-51.wav
```

Export an object master. `--format damf` writes `out/film.atmos`,
`out/film.atmos.metadata` and `out/film.atmos.audio`. `--format adm` writes
`out/film.wav`, an ADM BWF file. The Dolby Encoding Engine takes the DAMF set
as it is. It takes the ADM BWF file only if you add `--dolby-origin-tag`,
which is off by default. Each run lists what the format could not carry, and
the encoder may merge objects. See [object export and its
limits](docs/status.md#object-export).

```text
oadec decode film.thd --format damf -o out/film
oadec decode film.thd --format adm -o out/film
oadec decode film.ec3 --format damf -o out/film-joc
```

To write only the header and the metadata of a DAMF set, without its audio
file, add `--metadata-only`. Use a new output name: an existing
`.atmos.audio` file is not replaced. See [metadata
only](docs/output.md#damf-metadata-only).

```text
oadec decode film.thd --format damf --metadata-only -o out/film-meta
```

Check a finished master, also one that was edited or that another tool wrote.
An encoder can take a set with an edit that went wrong and place its sound
elsewhere without a word. See [checking a master](docs/master-check.md).

```text
oadec master-check out/film.atmos
oadec master-check out/film.wav --json
```

See [more command examples](docs/status.md#more-command-examples) for
diagnostics, metadata, programme selection and pipes. A script can follow a
run with `--events`: see [events and
reports](docs/streaming.md#machine-readable-progress-and-delivery-reports).

## Status

| Feature | State |
|---|---|
| TrueHD and DVD-Audio MLP | Done. TrueHD decodes all four presentations, including the 16-channel object presentation. DVD-Audio needs one sample rate for all channels. |
| AC-3 and E-AC-3 core | Done, including enhanced coupling and transient pre-noise processing. One known difference: Dolby's decoders decorrelate coupled channels when they decode E-AC-3 to channels. oadec does this only for standard coupling, with the [experimental `--decorrelate`](docs/status.md#experimental-coupling-decorrelation). |
| Object audio and metadata | TrueHD Atmos and E-AC-3 JOC export to DAMF and ADM BWF. |
| Object rendering | Both codecs passed exams against Dolby's renderer in 2.0, 5.1, 5.1.2, 5.1.4, 7.1, 7.1.2, 7.1.4 and 9.1.6. A later TrueHD exam in 7.1.4 [did not pass](docs/render.md#the-sealed-films-of-round-19); the default render timing has changed since, and [did not pass](docs/render.md#the-player-timing-on-whole-films-round-20) a measurement of its own on whole films. Binaural is a virtual 7.1.4 through the HRIR set you give; it is not a copy of Dolby's headphone sound. |

## How it is verified

TrueHD presentations 0–2 match FFmpeg bit for bit on six whole films. The
object presentation is bit-exact with Dolby's object decoder, apart from a
gain and dither that Dolby adds on some titles. On the titles that Dolby's
decoder refuses, it is byte-identical to truehdd. At some seamless branches
truehdd 0.7.1 leaves out an access unit that oadec
[keeps](docs/truehd.md#seamless-branches), as Dolby's decoder does.

E-AC-3 is lossy, and decoders of it do not agree bit for bit, so the measure
is the size of the difference. In November 2026 the JOC objects of forty
seconds of each of 127 tracks were compared with Dolby's object decoder. For
the median object of a track, the difference is 104 dB below the signal on the
median track and 80 dB on the worst; single objects can be further away.

The rendering exams compared 30-second windows of films held out from
development with Dolby's renderer, under rules sealed beforehand: in nine
windows of ten, the difference had to be at least 30 dB below the signal on the
worst loudspeaker and 35 dB on the others. No 9.1.6
exam title had a bed with more channels than the LFE. Such beds were examined
later on synthetic streams, not films, and passed within 0.006 dB. A bed set
that was not measured is reported by the render where the stream asks to
distribute it ([bed channel distribution](docs/render.md#bed-channel-distribution)).

The TrueHD exams were taken with the render timing that was the default up to
0.21.0. In a later exam that timing met the criteria on seven of eight unseen
TrueHD films and failed on the one measured from end to end, in 10 of its 1608
windows. The default is now the timing measured on Dolby Reference Player. It
met the criteria on all eight films, but was measured there for information
only. See [the sealed films of round
19](docs/render.md#the-sealed-films-of-round-19). A measurement of its own on
whole films did not pass in round 20: it was nearer to Dolby's render than the
old timing wherever the two differ, with errors of at most -99.7 dBFS, but not
everywhere by the margin that had been asked for
([the result](docs/render.md#the-player-timing-on-whole-films-round-20)).

See the [full status table](docs/status.md#status), the [verification
suite](docs/status.md#how-it-is-verified) and the [rendering
exams](docs/status.md#rendering-exams).

## What it does not do

No encoding, dynamic range control, dialogue normalisation or downmixing of a
channel presentation. The renderer handles point objects, bed channels, gains
and ramps. It renders every object as a point, whatever its size. It leaves
intermediate spatial format (ISF) objects silent and says how many there were.
Binaural rendering needs a set of head-related impulse responses that the user
supplies. See [the full limits](docs/status.md#what-it-does-not-do).

## Documentation

A release archive holds the program, this file, the licence and the changelog.
The documents below are in `docs/` of the [repository](https://github.com/blast1see/oadec).

- [Status and verification](docs/status.md)
- [Sample outputs](docs/output.md), [streaming](docs/streaming.md) and [rendering](docs/render.md)
- [Conformance rules](docs/conformance-rules.md) and [exit codes](docs/exit-codes.md)
- [Matroska input](docs/matroska.md) and [MP4 input](docs/mp4.md)
- [Checking a finished master](docs/master-check.md) and [comparing object metadata](docs/compare-metadata.md)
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

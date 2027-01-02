# Outputs of a decode to samples

`oadec decode` writes the samples of a stream, or of a render of its objects,
in one of four containers, in the sample format the decode makes or in the one
asked for, as one file of every channel or as a mono file of each. The object
outputs (`--format damf`, `--format adm`) are of another kind and are described
in the [README](../README.md) and [`dolby-tools.md`](dolby-tools.md); the
sample containers, sample formats, mono files and `bext` chunk below do not
apply to them, and `--sample-format` and `--split-mono` with either are refused
(exit 2). They take `--on-layout-change split`, which writes a set for each
configuration of a TrueHD stream and for each part of an E-AC-3 programme that
has objects (`OUT.atmos`, `OUT.002.atmos`, ...; `OUT.wav`, `OUT.002.wav`, ...
for ADM), named as the parts of a sample output are
([`streaming.md`](streaming.md#an-object-output-that-splits)).

`--render-timing stream|player` requires `--render`. TrueHD renders use the
timing measured on Dolby Reference Player at its default setting (`player`)
unless `stream` asks for the stream's exact positions and ramps. E-AC-3 JOC
uses stream timing with either value. See [Render timing](render.md#render-timing).

## Where an E-AC-3 output begins

A channel decode of E-AC-3 or AC-3 begins with the 256 samples of the decoder's
delay (5.3 ms at 48 kHz), as FFmpeg's does. The object outputs and `--render`
leave them out, as Dolby's decoder does, so the same moment comes 256 samples
earlier in them than in the channel decode of the same file, and their output is
256 samples shorter. Take the difference off before you line one up with the
other ([`eac3.md`](eac3.md)), or decode the channels with
`--drop-decoder-delay`.

### `--drop-decoder-delay`

`oadec decode IN.ec3 --drop-decoder-delay -o OUT.wav` leaves those 256 samples
out. What is written is, byte for byte, what is written without the option less
the first 256 samples of every channel: 256 at every sampling frequency, in
every container and sample format, to a file, to a pipe and with `--split-mono`,
of the core alone and of each programme of `--programme all`. The output is that
much shorter and nothing is put at its end. It is off when absent.

- **With `--on-layout-change split`** a part loses its first 256 samples where
  the decoder begins anew, which is where the sampling frequency changes, or the
  channels of the core (its `acmod` or `lfeon`). After a change of the
  sampling frequency such a part is what its frames alone decode to with the
  option. Where only dependent substreams come or go
  the decoder of the core goes on, the part begins in the middle of the sound,
  and nothing is left out. One output that goes on through a change (`fixed`, or
  no value) loses the 256 samples at its beginning alone.
- **What the reports say.** `samples` and `delivery.length` are of what was
  written. `delivery.length.dropped_delay_samples` is the number left out, per
  channel and of all parts together; the two add up to the length without the
  option. Units, byte offsets and the durations of the stream are those of the
  stream, as without it, and so is the exit code.
- **A stream of 256 samples or fewer** gives an output with no sample in it, and
  exits as it does without the option. Where the stream is cut, or the output
  ends at a change, that output is partial, as it is without the option.
- **Refused, exit 2:** a TrueHD stream, whose decode has no such delay, and
  `--format damf`, `--format adm` and `--render`, which never have it.

## Names in a DAMF header

The `.atmos` file is YAML and names the two other files of its set. A name
that YAML reads as something else is written in quotes: one with ` #` in it,
which would begin a comment, or `: `, one that begins with `- `, a blank, a
quote or another character of the syntax, and one with a control character.
Any other name is written as it is, as before; `film#1`, `it's` and Turkish
letters need no quotes. Dolby Media Encoder 4.0.1 read a set named `film #1` and
encoded its three objects to TrueHD, each with its own samples to within the
dither; the other names in quotes were not tried with Dolby's tools.

## DAMF metadata only

`oadec decode -p 3 --format damf --metadata-only -o OUT INPUT` writes
`OUT.atmos` and `OUT.atmos.metadata` for TrueHD Atmos and E-AC-3 JOC.
The header still names `OUT.atmos.audio`, as it does in a complete set. This
command leaves any existing audio file untouched. Dolby tools need the audio
file to open the set. This mode replaces a symbolic link at either output name
and leaves the file it leads to alone. A complete set follows the link instead
([below](#when-output-files-open)). The two files take
their names together once both are whole, and until then an older set at the
same base name stays as it was ([below](#when-output-files-open)). A decode
that could not go on leaves no file in this mode, where a complete one leaves
partial output.

On TrueHD, this mode checks parity and CRC wherever the directory declares them,
and the timing for invalid seamless branches.
An unchecked segment without a trailer can still be read when its last word
could discard samples or a declared restart is beyond the first block. Those
cases read at most one buffered major-sync interval of object audio blocks.
If a missing restart fills the buffer, the parser retains the state reached by
reading that interval. Valid checksums can hide malformed audio headers, and
missing or repeated units can escape detection. After damage, a restart in
the second block of a unit is seen at the next restart in a first block, so
a change of channels there ends the set later than in a complete decode.
Use [`oadec verify`](exit-codes.md)
for more thorough stream checks.

On E-AC-3, the set ends where a complete one does, at a change of the sampling
frequency or, without `--on-layout-change split`, of the objects, and is
partial then too. A concealed carrier uses the duration of its position in the
trustworthy access unit on the metadata clock without adding events, up to the
[silence limit](eac3.md#a-frame-with-a-failed-crc). `--on-crc-error decode`
selects the checksum handling of 0.19.0 for this output too. See [E-AC-3 CRC
handling](eac3.md#a-frame-with-a-failed-crc).

| Input, output or option | Behaviour with `--metadata-only` |
|---|---|
| Named input or stdin (`-`) | Both accepted |
| Named output base | Required. `-o -` is refused |
| `--no-bed-conform`, `--warp-mode`, `--trim-mode`, `--fps`, `--all-events`, `--isf` | Apply to the header and events as in a complete set |
| `--on-layout-change split` | A set of metadata for each complete one the option gives |
| `--keep-duplicates` | TrueHD only, as for a complete set |
| `--sparse-as-printed` | E-AC-3 JOC metadata parsing |
| `--on-crc-error conceal\|decode` | E-AC-3 only. Concealment is the default |
| ADM, other sample formats, `--render`, `--render-timing`, `--split-mono`, `--start` | Refused |
| `--report`, `--json`, `--events` | Accepted. The report says `"audio_written": false` |
| `--loss-report`, `--pipeline-stats`, `--joc-tap`, `--on-error`, `--on-burst`, `--fill-missing`, `--threads` | Refused |
| `--joc-compat`, `--no-clip-gain`, `--flat-quadrature`, `--steep-as-printed`, `--no-dither`, `--no-tpnp`, `--ecpl-spec`, `--aht-coupling-fill` | Refused |
| `--joc-lag`, `--joc-low-band`, `--joc-phase`, `--joc-low-fir` | Refused |

## Containers: `--format`

| `--format` | What is written | Sizes | To standard output (`-o -`) |
|---|---|---|---|
| `pcm` | Headerless samples, interleaved, little-endian | none | yes |
| `wav` (the default) | `WAVE_FORMAT_EXTENSIBLE`: a 40-byte `fmt ` with the valid bits, the channel mask and the subtype (PCM or IEEE float), for floats a `fact` chunk (below), then `data` | 32-bit; a file past 4 GiB becomes RF64, its `JUNK` chunk the `ds64` | yes, with sizes of `0xFFFFFFFF` ([`streaming.md`](streaming.md)) |
| `caf` | Core Audio Format: `desc` (`lpcm`, little-endian, integer or float), `chan`, then `data` | 64-bit | no |
| `w64` | Sony Wave64: the chunks of WAVE under GUIDs, the same extensible `fmt `, for floats a `fact` chunk, 8-byte alignment | 64-bit | no |

The samples are the same bytes in every container: a `caf` or `w64` file
holds exactly what `--format pcm` writes, after its header.

A file of floats, WAVE or Wave64, has a `fact` chunk between `fmt ` and
`data`, as the WAVE format asks of every format that is not integer PCM:
the samples of each channel (`dwSampleLength`), written with the sizes when
the file is closed, or dropped. In WAVE it is 12 bytes, a 32-bit count; in
a file that becomes RF64 the count is `0xFFFFFFFF` and the samples are
counted in `ds64` (`sampleCount`), as RF64 has it. In Wave64 it is 32
bytes, its GUID (`fact` and the twelve bytes of the others), its size and a
64-bit count. A WAVE stream to standard output has it too, its count
`0xFFFFFFFF` like its sizes ([`streaming.md`](streaming.md)). Up to 0.13.0
there was none: every E-AC-3 decode and every render written as `wav` or
`w64` in the decode's own floats, or in `--sample-format f32`, now has 12
bytes (32 in Wave64) more before its samples, and the samples are the same
bytes. A file of integers is unchanged.

CAF and Wave64 are for programs that read no RF64, or files that are past
4 GiB and have to stay one file. Both state their sizes in the header, which
is written when the file is closed; a pipe cannot be gone back over, so `-o -`
with either is refused (exit 2) in a sentence that names the format.

The `chan` chunk of a CAF file says what the channel mask of a WAVE file of
the same decode says: `kCAFChannelLayoutTag_UseChannelBitmap` with the same
bits (CAF's channel bitmap gives each bit the speaker WAVE gives it), or,
where the mask is 0, `kCAFChannelLayoutTag_DiscreteInOrder` with the number
of channels, which names none of them. The DAMF set's audio file is CAF as
well, written by the same writer, in its own form (big-endian 24-bit
integers, no `chan`); it is unchanged.

Where a channel has no bit in the mask (an object, a wide loudspeaker), a
WAVE, CAF or Wave64 output warns that it writes an unassigned mask. Headerless
samples (`--format pcm`) carry no mask and are warned of nothing, from a TrueHD
stream and, since round 11, from an AC-3 or E-AC-3 stream too.

## Sample formats: `--sample-format`

When it is absent, a decode writes the samples it makes:

| Decode | Samples |
|---|---|
| TrueHD and MLP | 24-bit integers (`s24`), the lossless samples |
| AC-3 and E-AC-3 | 32-bit IEEE floats (`f32`) |
| `--render` | 32-bit IEEE floats (`f32`) |

`--sample-format s24`, `s32` or `f32` writes that format instead, little-endian
in every container. The format the decode makes, asked for by name, writes
the same file as when nothing is asked. A conversion follows one rule:

- **Integers to wider integers** (`s24` to `s32`): shifted left by eight bits.
  Exact.
- **Integers to floats** (`s24` to `f32`): divided by 2^23. Exact, since a
  float has 24 bits of significand: -2^23 becomes -1.0, and 2^23-1 becomes
  1 - 2^-23 (the largest float below 1.0 is 1 - 2^-24, which no `s24`
  sample becomes).
- **Floats to integers** (`f32` to `s24` or `s32`): multiplied by 2^(bits-1),
  which is exact, rounded to the nearest integer, a tie to the even one, and
  clipped to the integers: what is 2^(bits-1) or more becomes 2^(bits-1)-1,
  what is below -2^(bits-1) becomes -2^(bits-1). So -1.0 is the smallest
  integer, exactly, and +1.0 is one step above the largest and is clipped to
  it. A float that came from a 24-bit integer becomes that integer again. A
  NaN, which no decode makes, becomes 0.

The scale is the one the integers-to-floats direction uses, so that the two
directions meet. It is also FFmpeg's: measured in round 10 on E-AC-3
decodes and renders, `ffmpeg -c:a pcm_s32le` of oadec's float file gives
oadec's `s32` samples, every one. FFmpeg's `pcm_s24le` does not give oadec's
`s24`: it converts to 32-bit integers first and drops the low byte, which
rounds down, so that 14 to 49% of the samples of those decodes were one step
below oadec's, and none above. oadec rounds to the nearest 24-bit integer
directly.

A conversion to integers that clips says so, on standard error, whatever else
the run writes; here, the 2.0 render of a one-minute TrueHD stream with
`--sample-format s24`:

```text
warning: 427 samples clipped to 24-bit integers (peak +2.08 dBFS); a gain of -2.09 dB or lower would avoid it, and --sample-format f32 keeps them
```

The count is of samples written at an end of the integers, the peak is the
largest magnitude converted, and the gain is the one, rounded down to a
hundredth of a dB, that brings the peak to the largest float the conversion
keeps: 1 - 2^-23 for `s24` (the float above it rounds up to 2^23) and
1 - 2^-24 for `s32`, the largest float below 1.0. Where the rounding of the
gain or of the product would still clip, the gain said is a hundredth lower:
applied to the floats as a 32-bit factor or in double precision, it clips
nothing. With `--json` or `--report`, the report has the same in `clipped`:
`samples` always, `peak_dbfs` (`null` where the peak is 0, as of silence),
and `gain_db` (`null` where nothing was clipped); with no conversion to
integers it has no `clipped`. A render to floats has the samples above full
scale in `above_full_scale`, with the same fields. A clip does
not change the exit code: the samples written are the decode, in the format
asked for, and the run says what that format could not hold and what avoids
it. A TrueHD decode never clips, since its integers only widen.

A render to integers is the float render by this rule. A float render is not
clipped: a sample above full scale stays in the file, and the run says how
many there were, their peak and the gain that brings them under full scale ([`render.md`](render.md)).

## A mono file of each channel: `--split-mono`

`--split-mono` writes each channel to a file of its own instead of one file
of every channel, in the container and the sample format asked for, as the
samples are decoded. The files are made when the first frame says how many
channels there are; a stream that is refused, or holds nothing, leaves none.

**Names.** A file is named by the channel's label, put before the extension
of the output named, or after a name that has none:

```text
oadec decode film.thd -p 2 --split-mono -o film.wav
    film.L.wav film.R.wav film.C.wav film.LFE.wav film.Lb.wav film.Rb.wav ...
oadec decode film.thd -p 2 --split-mono --format pcm -o out/film
    out/film.L out/film.R ...
```

The label is the one the run prints for the channel: the `channels:` line of
a TrueHD decode, with `obj1`, `obj2`, ... for the objects of presentation 3
after the bed's labels; the channels of the programme of an AC-3 or E-AC-3
decode, in the order written; the loudspeakers of a render, in the order of
its layout ([`render.md`](render.md)), and `L` and `R` of a binaural render.
A character other than an ASCII letter, a digit, `-` or `_` becomes `_`, a
channel without a label is `chN` (counted from 1), and a label met a second
time, in capitals or not, takes its position after a `-` (`L-3`), as often as
it takes to differ from every name before it, so that no two files are one,
also where the file system does not tell `L` from `l`.
With `-p all` or `--programme all`, the member's file is split:
`film.p2.L.wav`, `film.g0.L.wav`. With `--on-layout-change split`, each part
is split, by the labels of its own layout: the part's name first, as the
parts are named without `--split-mono`, then the channel's label, so that a
stream that goes from 2.0 to 5.1 writes

```text
oadec decode film.thd --on-layout-change split --split-mono -o film.wav
    film.L.wav film.R.wav
    film.002.L.wav film.002.R.wav film.002.C.wav film.002.LFE.wav ...
```

An output named without an extension is split the same way, the label after
the part's number: `-o film` writes `film.L`, ..., then `film.002.L`, ...

The output named is not itself made.

The run lists the files after its summary, in the order of the channels
(`split into 8 mono files: film.L.wav film.R.wav ...`), a line for each part
of a split layout; the JSON report of `--json` and `--report` lists them as
its `parts`, part after part, with `split_mono` true.

**Masks.** Each file of a WAVE, CAF or Wave64 output states its channel: the
mask of a mono file is the channel's own speaker bit, and 0 where WAVE has
none (an object, a wide or top middle loudspeaker, the second LFE). A mono
file carries its bit even where the file of every channel has a mask of 0
because another channel has none, as in a render to 7.1.2 or 9.1.6.
The run warns of the files without a bit by their channels, as a render's
note does (`warning: WAVE has no channel mask bit for obj1, obj2; writing an
unassigned mask in their files`), and of nothing where every file has its
bit: the mask of 0 of the whole output, for a channel without a bit or for
`--order stream`, is not written. Headerless files state no channel, and
are warned of nothing.

**What it costs.** Each file buffers a megabyte before it writes; nothing of
the stream is held whole. Each sample is copied to its channel's buffer on
the way: on the one-minute streams measured in round 10, a split decode took
13 to 24% longer than the same decode to one file, a split 7.1.4 render 9%.
A WAVE file of one channel becomes RF64 on its own when it passes 4 GiB.

**Refused** (exit 2): `-o -`, since standard output is one stream; and the
object outputs. Up to 0.13.0 `--on-layout-change split` was refused with it
too, since the channels of a layout after a change could be named otherwise;
each part is now named by its own.

## A `bext` chunk: `--bext`

`--bext` puts a `bext` chunk, the Broadcast Wave Format's of EBU Tech 3285,
in each WAVE file the decode writes: the one file, each mono file of
`--split-mono`, each part of `--on-layout-change split`, the file of each
presentation of `-p all`, and the WAVE file of `--render`. Without it the
files are what they were before the option, byte for byte.

The chunk is version 1, 602 bytes: the fields of Tech 3285 up to the coding
history, which is empty. What oadec writes in each:

| Field | Bytes | Written |
|---|---|---|
| `Description` | 256 | empty (zero) |
| `Originator` | 32 | `oadec`, the rest zero |
| `OriginatorReference` | 32 | empty |
| `OriginationDate`, `OriginationTime` | 10, 8 | empty |
| `TimeReferenceLow`, `TimeReferenceHigh` | 4, 4 | the time reference (below), a 64-bit count split in two |
| `Version` | 2 | 1 |
| `UMID` | 64 | zero: none |
| `Reserved` | 190 | zero |
| `CodingHistory` | 0 | none |

Version 1, not 2: version 2 adds loudness fields, which oadec does not
measure, and whose value for "not measured" the version 2 text sets; an
empty field of version 1 says nothing it does not know. The date and time
are left empty because no clock is read: a decode writes the same bytes on
every run, with `--bext` as without it.

**The time reference** is the sample of the stream the file begins at,
counted from the first sample of the stream at the file's sampling
frequency. A decode from the start writes 0. A TrueHD decode with `--start`
writes the sample it starts at, the one its line `starting at sample N` on
standard error names: the first major sync at or after the time asked for.
A part of `--on-layout-change split` begins where the part before it ends:
the samples of the parts before it, at their rate, are its reference; where
the sampling frequency changes, that count is carried over to the new rate,
rounded to the nearest sample. The count is of the samples written, so a
stretch of the stream the decode did not write (one it dropped as damaged,
or a presentation that was gone) is not in it. With
`--drop-decoder-delay` the first file writes 0 too. A later part where the
decoder began anew counts the samples left out at its beginning, and its
reference is the one it has without the option; a part where the decoder went on
has the sound 256 samples earlier than without it, and a reference 256 less. `--render` takes no
`--start` and writes 0. EBU Tech 3285 counts the time reference from
midnight; oadec counts from the stream's first sample, so a program that
shows it as a time of day shows a decode from the start at 00:00:00, and a
file that begins later at the time into the stream it begins at.

**Where it goes**: after the `JUNK` chunk that a file past 4 GiB turns into
`ds64`, before `fmt `. The `fmt ` and `data` chunks are those of the file
without it, `data` 610 bytes further on; a file that becomes RF64 does so as
one without the chunk would, its `ds64` first as RF64 asks.

**Refused** (exit 2): any container but WAVE (`--format pcm`, `caf`,
`w64`), the object outputs (`--format damf`, `adm`; the ADM file keeps
the chunks of its own, `axml` and `chna`, as before), and `-o -`, whose
WAVE header is the stream's ([`streaming.md`](streaming.md)).

## When output files open

A decode opens its output after it opens the input, recognizes the stream,
and accepts the job. Reports are written after the decode produces their
results. A destination that refers to the named input file is refused,
including through a link. An output of objects or a render (`--format damf`,
`--format adm`, `--render`) loses nothing where its input is renamed or deleted
once it has been read: the report of `--report` is written, and over neither
that input nor a file that has its name by then. The checks that go over a
TrueHD file beside the decode open it before the decode begins, and judge that
file to its end, whatever has its name meanwhile.

**The file that is there stays until the new one is whole.** Samples, renders,
DAMF sets, ADM files, the reports of a decode, `--pipeline-stats`,
`--loss-report` and the streams of `repair`, `thd-demux` and the `eac3-*`
commands are written to a new file in the folder of the output,
`.oadec-<process>-<n>.tmp`.
Once the last byte and the sizes in the header are written, the file is moved
onto its name. A run that fails, or that is stopped from outside (Ctrl+C, a
process killed), leaves the earlier file byte for byte as it was. Still
written in place are `verify --trace-fifo` and the event log of `--events`,
which is read while it is written.

- **Space.** Until the move the disk holds the old file and the new one: an
  output that replaces one of its size needs its size free.
- **When the power goes.** An output that takes the place of an earlier one is
  forced to the disk before the move, every file of its set with it, so that
  the name has the old bytes or the new ones as far as the drive and the file
  system keep what they report as written; this was not tried by cutting the
  power. An output under a new name is not forced there: the system writes it
  out in its own time, and one finished seconds before the power goes can be
  short or empty under its full name. Forcing it costs time and saves no
  earlier file. Outputs that are moved one by one are all on the disk before
  the first of them is moved: the presentations of `-p all` without a report,
  the two streams of `thd-demux`, and the loss reports of the sets of
  `--on-layout-change split`. One that cannot be forced there is a failed
  write (below), and every earlier file stays.
- **A run stopped from outside** leaves its `.oadec-*.tmp` file. Nothing reads
  it, and it can be deleted once no oadec runs in the folder.
- **Files that belong together**, the mono files of `--split-mono`, the files
  of a DAMF set and the parts or sets of `--on-layout-change split`, are moved
  together once all of them are whole; where one cannot be moved, those moved
  before it are put back.
  Until all have moved, the old files are kept as
  `<name>.oadec-old-<process>-<n>`. Members of `-p all` and `--programme all`
  are moved each on its own, once every one of a run without a report is
  whole.
- **A DAMF set is never mixed.** Its `.atmos` file, which names the other two,
  is taken away before the first of them is moved and comes last. A run killed
  between the moves leaves the old set, the new one, or a name without its
  `.atmos` file, which no tool opens as a set. The old `.atmos` file is then
  `<name>.atmos.oadec-old-<process>-<n>`.
- **A file named `*.oadec-old-*` is an earlier output**, and can be the only
  copy of it. A run killed between two of the moves can leave names of both
  sets, and the old files of those it moved under such names: moved back to
  `<name>`, they are the old set again. An empty one is none of them, and must
  not be moved onto a file: where the file system has no hard links it only
  held the name until the old file was moved to it, and that file is still at
  `<name>`. Where `<name>` is of 200 bytes or more, the old file is kept as
  `.oadec-old-<process>-<n>` alone. A run that could not put a file back
  itself says which name has the new file and where the old one is.
- **Links.** A symbolic link is followed: the file it leads to is replaced,
  and the link stays. Only `--metadata-only` replaces the link itself
  ([above](#damf-metadata-only)). Of a file with several hard links only the name given
  gets the new file; the others keep the old one.
- **Devices, named pipes and named data streams of a Windows file** have no
  name a file can be moved onto, and are written as they are opened; what a
  failed run wrote there stays. `film.wav::$DATA` is the file `film.wav`.
- **A name that ends in a separator** is that of a folder, and is refused. The
  base name of a DAMF set or an ADM file has its extension added instead and
  loses the separator: `-o film/` writes `film.atmos` and its two files, or
  `film.wav`, beside a folder `film` and not in it.
- **A file closed to writing** is refused before the decode, as is a folder in
  which no file can be made. On Unix the new file has the mode of the one it
  replaces; on Windows it has the permissions the folder gives a new file.
- **A file another program holds**, however it shares it, cannot be replaced
  on Windows, unless it lets the file be deleted. The decode runs, and the move
  is tried again for a little over a second; then the whole output is kept beside
  its name as below, the error says where, and the run exits 2.

**Partial output has a name of its own**: `.partial` before the extension,
`film.partial.wav` (`film.partial` for a name without one), and
`film.partial-2.wav` (up to `-9`) where that name is taken by the input, by a
file closed to writing or by what is no file. The number of a part and the
label of a channel or a member are no extension: `film.002.partial`,
`film.p0.partial`. The partial set of `film` is the DAMF set `film.partial`:
`film.partial.atmos`, `film.partial.atmos.metadata` and
`film.partial.atmos.audio`, whose header names the files as they are, so that
it opens as any other. To rename the set by hand, change the names after
`metadata:` and `audio:` in its `.atmos` file with those of the files: left as
they are, they lead to files that are gone, or to those of a later partial
set. Its three files have one number, the first that is free
for all of them. An earlier partial file is replaced. No other file of the
command may have a name partial output of one of its files can take: `-o
film.wav --report film.partial.wav` is refused before anything is opened, and
so are such names of an HRIR, of an `eac3-ecpl-inject` plan and of a file
standard output is redirected to. `film.wav` is not touched. A warning
says where the output is and why:

```text
warning: the output is partial (the input ends inside its last unit): film.partial.wav
```

| The output is partial where | Exit code |
|---|---|
| the decode could not go on after samples were written | 2 |
| it ends where the channels or the sampling frequency of the stream changed | 7 |
| it is of objects, and those of an E-AC-3 stream end or become others ([`joc.md`](joc.md#where-the-objects-end)) | 7 |
| the input ends inside its last frame or access unit: a copy or a download that was cut | as without it |
| it is whole and its name could not be had (above) | 2 |

With `--split-mono` and `--on-layout-change split` every file of the output is
partial then, every DAMF set and ADM file of a split object output too. An output of full length is no partial one: a decode that
concealed a damaged frame (exit 7) takes the name asked for. Where no sample
was decoded, no file is left. Where `--drop-decoder-delay` left out every
sample there was, the file is kept without a sample. The end of the input is told from its last
bytes, of a pipe as of a file, so an input cut exactly between two units reads
as whole, and so does one cut between an E-AC-3 independent frame and its
dependent one, or a TrueHD one cut after a damaged unit with no major sync
between. Padding and tags behind the last unit cut nothing off, but for a tag
of less than 20 bytes behind a TrueHD stream. A repair copies the cut unit with the rest, and its output is
whole.

On Windows, oadec checks a named input without blocking other writers.
A different destination that shares its creation time and is already
open for reading can also be refused. So can two destinations of one creation
time that other programs keep to themselves, so that neither can be opened to
be told from the other: they can be two names of one file. Keep destination
paths stable during the identity check. For DAMF, ADM and render, the
destination names are checked before the writers open them. Keep those
paths stable between the check and the open.

A file redirected to standard input is protected as a named input is.
Audio files, reports and HRIR inputs are checked against each other before
an event log or an output is opened. The check covers the names a decode may
generate, later parts and channel files included. On Windows an alternate
data stream counts as its base file, for the input too: the file an input
stream is in, and every other stream of it, are refused as the input is, under
every name the file has by then. A stream redirected to standard input is
protected by itself alone. A shell that empties a file for `>`
does so before oadec starts, which no check can undo.

With `-p all --split-mono`, the first decoded frame gives each
presentation's actual output channels and thus its final file names.
The channel paths are checked before opening the files of that
presentation. A collision in a later presentation can take back the
new files already opened by the decode. With `-p all --json` or
`--report`, a collision fails its member while the others can proceed.

## When writing fails

A write that fails takes back every file of what it ends, finished or not
(these are the new files beside the names, and earlier files stay as they
were), and the run says why in the line of its error, which names the file it
could not make, or could not write or close (`writing <file>: <reason>`)
(exit 2). Writing is the making
of a file, every write to it, and its closing, where the sizes go into the
header; it fails where the system refuses one of them: a full disk, a drive
gone, a name that is a directory or is not allowed. It fails too where the
metadata of an ADM file does not fit: the size of its `axml` chunk is a 32-bit
number in RF64 as well, and the run ends before the text passes it, just under 4 GiB.
The rule holds in every
container (`pcm`, `wav` and the RF64 a `wav` becomes, `caf`, `w64`), with
`--split-mono` and `--on-layout-change split`, for the object outputs
(DAMF, ADM) and for `--render`. What a failure ends, and so takes back:

| Output | Ended by a failed write, and taken back |
|---|---|
| one file | the file |
| `--split-mono` | the file of every channel |
| `--on-layout-change split` | every part, the ones closed before too |
| `-p all` without `--json` or `--report`, of a file or a pipe (a pipe is read whole first) | the file of every presentation; one that is whole and cannot have its name is no failed write, is kept beside it, and leaves the others theirs |
| `-p all` with `--json` or `--report`, of a file or a pipe, and `--programme all` (read as they arrive) | the files of the member that failed: each member is a decode of its own, which the report lists as failed, and the others are written on and kept |
| DAMF | the three files of the set |
| ADM | the file |
| `--render` | the file, or the file of every loudspeaker |

**Why.** A file a failed write leaves behind is not the decode, and nothing
in it says so: the samples in the buffer when the write failed never reached
it, a header written at the close says what was handed over and not what is
on the disk, or says nothing where the close failed too. A program that reads
it reads a shorter decode, or a broken one, as the decode. The run cannot
mend it, since what failed is the writing; and the commonest failure, a full
disk, is one the space of the files given back helps. A refused stream or
one that holds nothing leaves no output of the run. Without taking back a
failed write, the run would leave a file of samples it could not stand
behind. A run stopped from outside sees nothing and takes nothing back: what
it wrote stays, in the new file beside the name.

**What it does not take.** A file the run did not make is not taken back:
the set or the file that was at the names stays, whichever file of the new one
could not be made or written. Nor does a
decode that fails on its stream take its files back: one that cannot read
its input to the end, or cannot go on decoding it, has written what it
decoded, sample for sample, and closes its files on that with their sizes,
as partial output (above; exit 2, or 7 where the run delivers what came before
a change of configuration, [`exit-codes.md`](exit-codes.md)). Where one of them
cannot be closed, that is a failed write, and the table above holds for it.
Standard output (`-o -`) is one stream that is gone once
written: a write that fails there ends the run, as a receiver that closes it
does ([`streaming.md`](streaming.md)).

Only a regular file is removed during rollback. Directories, devices, named
pipes and symbolic links stay where they are. A path is tried once. The run
reports a file it could not remove on standard error before the error that
ended it, whatever it writes: samples, a report, the stream of `repair`,
`thd-demux` or an `eac3-*` command, the set of `atmos-author`:

```text
warning: .oadec-4711-0.tmp could not be taken back after the failed write: <the system's reason>
```

The exit code is that of the failure (2).

## Which programs read them

Measured in round 10 with FFmpeg (a build of 2026-11-30) and SoX 14.4.2 (its
Windows build), on oadec's files of three TrueHD decodes (5.1, 7.1, and the
twelve channels of presentation 3 of an object stream), two E-AC-3 decodes
(7.1 and 5.1) and three renders (7.1.4, 9.1.6, binaural), each in the
decode's own sample format and in `s24`, `s32` and `f32`, as one file and as
mono files. What a program reads back is compared sample for sample with
oadec's `--format pcm` output of the same decode.

| | `wav` | `caf` | `w64` | `--split-mono` |
|---|---|---|---|---|
| FFmpeg | every sample, in every format | every sample, in every format | every sample, in every format | every file, in all three |
| SoX 14.4.2 | integers: every sample; floats: below | not read: no CAF handler | not read: no Wave64 handler | the WAVE files, as `wav` |

FFmpeg reads the channel masks as oadec writes them: `5.1(side)`, `7.1`,
`7.1.4` and `stereo`, no layout where the mask is 0 (presentation 3, 9.1.6),
and the loudspeaker of each mono file (`FL`, `TFL`, ...; none for an object
or a top middle or wide loudspeaker).

SoX's float path does not keep every bit. The floats of a TrueHD decode,
24-bit integers divided by 2^23, come back exact; those of an E-AC-3 decode
or a render, most of them, come back within 3.1·10^-8 (about 2^-25, below
-150 dBFS) of oadec's. The same decodes written as `s24` or `s32` come back
exact, so the difference is SoX's, not the file's.

Past 4 GiB: the 7.1 decode of an 84-minute TrueHD stream, 5.8 GB of
samples, written as `w64`, `caf` and `wav` (which became RF64). FFmpeg read
each back to the samples of `--format pcm -o -`, byte for byte; so did SoX
the RF64 file.

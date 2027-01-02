# Decoding a stream as it arrives

`oadec decode` to samples (`--format pcm`, `wav`, `caf` or `w64`) reads its
stream once, as it arrives, from standard input (`-`), and writes its samples
to a file or, as `pcm` or `wav`, to standard output (`-o -`) unit by unit.
`decode -p all` takes standard input into memory whole unless `--json` or
`--report` selects its streaming path.

```text
mkvextract tracks input.mkv 1:/dev/stdout | oadec decode - --format wav -o - | ffplay -
```

Nothing of the stream is held in memory but the units being decoded, a queue
of a megabyte between the reader and the decode, the 64 KiB at most that tell
the codecs apart, and what the checks of a TrueHD stream have still to look
at. The first samples are on standard output as soon as the first units have
decoded, long before the stream has ended.

A Matroska file can be piped in as it is (`oadec decode - -o film.wav <
film.mkv`): what is read of it is one audio track, chosen as
[`matroska.md`](matroska.md) says, and nothing else of the file is held. Below,
the stream is then that track. So can an MP4 file whose list of tracks is
before the media data ([`mp4.md`](mp4.md#from-a-pipe)).

## Which decode takes which path

| `decode --format pcm\|wav\|caf\|w64` | Path |
|---|---|
| `-` as input, or `-o -` as output | read once, as a stream |
| a file to a file, with `--json`, `--report`, `--on-layout-change` (or the hidden `--pipeline-stats`) | read once, as a stream: what those options report is of that path |
| a file to a file, with none of them | the decode it always was: the checks of `verify` read the file on a thread of their own beside the decode |
| `-p all`, a file to files | every presentation of a TrueHD stream in one pass (below); the stream is taken whole, as a decode of a file takes it, with the checks of `verify` beside it |
| `-p all` with `--json` or `--report` | every presentation in one pass, the stream read once, as a stream (below) |
| `--programme all`, to files | every programme of an AC-3 or E-AC-3 stream in one pass, the stream read once, as a stream, from a file or a pipe (below) |

For one presentation of a TrueHD stream in a file, the row *a file to a file,
with none of them* is the faster. A TrueHD decode hands
every access unit to the checks when it reads its stream once, and the checks
are then held to the decode; two readers of a file are not held to each
other, and on a processor whose cores differ in speed the one-pass decode of
a file measured up to a fifth slower. Both paths decode with the
same code (`decode::Delivery`), write the same bytes, say the same and end
with the same exit code, which a test holds on every fixture, clean and
damaged.

## Which commands read standard input as a stream

| Command | Standard input |
|---|---|
| `decode --format pcm`, `wav`, `caf`, `w64` | read as a stream, once, except for `-p all` without `--json` or `--report` |
| `info`, `verify` (with and without `--decode`), `emdf`, `oamd` | read once, as it comes (below) |
| `au` | read once as TrueHD. For AC-3 and E-AC-3, give a file |
| `decode --format damf`, `decode --format adm` | read once, as a stream, since round 10 (*Object outputs from standard input*, below) |
| `decode --render` | read once, as a stream, since round 11 (*A render from standard input*, below) |
| `decode -p all` without `--json` or `--report`, `compare`, `eac3-blocks`, and an object output with the hidden `--joc-tap` | taken into memory whole, then read as often as the command reads a file |

The commands of the last row read their stream more than once, and a pipe can
be read once; they hold standard input in memory for as long as they run, as
they always have. Reading them as a stream is a later round of work.

A file is read as it always was, by every command: what is below is of
standard input.

## The reports of a stream read once

`info`, `verify`, `emdf`, `oamd` and `au` read standard input once, on the
thread that runs the command, and hold no copy of it: what they hold is
bounded but for what a report keeps of every unit, which is small and grows
with the length of the stream (below). `au` treats that input as TrueHD.
Pass AC-3 or E-AC-3 to `au` by file name.

```text
mkvextract tracks input.mkv 1:/dev/stdout | oadec verify -
```

For the commands that detect the codec, the first 64 KiB tell the codecs
apart. A pipe that gives them a little at a time is read until they are
all there. Then the
stream is framed by the framer a walk over a file uses (an AC-3 family stream
cut where the reads of four megabytes of a file would cut it), and every
access unit or syncframe is lent in turn to each part of the command: the
walk of what the command reports, and the checks of `verify` that `emdf` and
`oamd` take their verdict from. A file of the stream is read twice for that,
the checks on a thread of their own; the pipe is read once and each unit is
looked at by both before the next is read. What the commands print, the JSON
they write and the exit codes they end with are those of a file of the same
bytes, but for the name: the stream is `<stdin>`.

What a run holds is a read of four megabytes, the head, and what the report
keeps: the findings, which are listed in full up to a limit and counted past
it. Measured in a release build on an idle machine, the most memory a run
held was 17.1 MiB for `info`, `verify`, `emdf` and `oamd` of a TrueHD stream
of 2.6 GB (16.8 MiB for `au`), and 17.3 to 17.5 MiB for an E-AC-3 stream of
some 500 MB; read whole first, as before, they held 2 505 to 2 514 MiB and
485 to 490 MiB. A test pipes 96 MiB into the commands and holds each to
64 MiB. What was measured is the most the process had held when the last
byte had been written into the pipe and before the pipe was closed: what the
command does once it has read the end (the last checks, the decodes of
`verify --decode` ending, the report being put together and printed) is not
in it.

The memory of a run is bounded but for these, which grow with the stream,
from a file as from a pipe:

- the event times `emdf` keeps of an E-AC-3 stream, eight bytes for each
  block of object metadata, of which it prints the first 24: some 250 bytes
  for every second of a stream that carries a block in every frame, under
  3 MB for three hours (twice that at most while the list grows);
- the decoder-buffer trace of `verify --trace-fifo`, a row for every access
  unit (some hundred bytes each, written when the stream has ended);
- the findings of `verify --max-per-rule 0`, which lists every finding in
  full: a damaged stream may have one in every unit. Such a pass also keeps
  every container cut in its protection that an E-AC-3 stream shows before
  it shows that it carries EMDF, and every frame that lost its container,
  until it knows; under any other limit it keeps as many as it lists, and
  counts the rest (round 8).

The last two are asked for, and are outside the bound of 64 MiB. What a
pass of `verify` held for each seamless branch of a TrueHD stream, and for
each frame of an E-AC-3 stream whose skip fields held six bytes that read as
a cut container, grew with the stream before round 8, and the walk over them
with its square: the timing model now keeps the first 64 branches, as many
as the report lists, and counts the rest; the E-AC-3 pass keeps as many cuts
and frames as a rule lists.

A known limit: `emdf` and `oamd` of an E-AC-3 stream take longer from a pipe
than from a file, 8.4 s against 4.6 s for the stream of some 500 MB above
(1.8 times; `info` and `verify` of it, and every command of a TrueHD stream,
take the same time from both). A file is read twice, the walk of the report
and the checks of `verify` each on a thread of its own, at the same time; a
pipe is read once, and each syncframe goes through the walk and then the
checks on the one thread.

`verify --decode` of a TrueHD stream decodes every presentation the stream
carries on a thread of its own, beside the scan, as it does for a file; the
units are handed to the decodes 64 at a time, as they are framed. The decodes
begin at the unit that carries the first major sync, and are handed the first
unit of the stream before it: a decode that cannot open at the first unit
stops there, as it does for a file, and no unit between the two is held.

A command that has what it needs before the stream has ended does not read
the rest: `au` once it has described its unit, and a command that refuses its
options once the head has told it the codec. Whoever writes into the pipe is
then told the pipe is closed (`SIGPIPE`/`EPIPE` on Linux, `ERROR_NO_DATA` on
Windows); `oadec` ends as it does for a file. A stream that ends inside a unit
is judged as a file that ends there; a read that fails ends the run with
`reading standard input: …` and exit code 2.

On a terminal the line that says how far the walk has got shows the bytes
read and the rate, and no bar, percentage or estimate: the length of a pipe is
not known.

## What goes where

With `-o -`, standard output carries the samples and nothing else: no
summary, no warning, no progress line, no verdict. All of that goes to
standard error, as it does for a decode to a file. What an AC-3 or E-AC-3
decode to a file prints on standard output, the report of its pass, goes to
standard error too.

`--json` replaces the summary and the verdict in text with a report in JSON.
It is printed on standard output for a decode to a file, and on standard
error, as its last line, for a decode to standard output. Warnings are still
said on standard error before it. `--report FILE` writes the same report to a
file as well, whatever the output is. `--report -` names standard output, and
`-o -` refuses it (exit 2): the two cannot share a pipe.

The report holds no time and no speed, so the report of the same stream is
the same file on every run:

| Field | What it is |
|---|---|
| `stream` | the name of the stream: its path, or `<stdin>` |
| `format` | `TrueHD`, `MLP`, `AC-3` or `E-AC-3` |
| `output` | `format` (`pcm`, `wav`, `caf` or `w64`), `channels`, `rate`, `mask`, `sample` (`s24le`, `s32le` or `f32le`); `null` where nothing was written |
| `samples` | samples written, per channel |
| `units`, `bytes` | access units or frame groups framed, and bytes read |
| `parts` | the files written, in order: one, or more with `--on-layout-change split`; empty to standard output |
| `events` | in the order of the units: `opened`, `config_change` (`unit`, `byte_offset`, `what`, `policy`, `old`, `old_rate`, `new`, `new_rate`), `finding` (`unit`, `byte_offset`, `rule`, `message`) |
| `findings` | what the verdict rests on, as `integrity:` says it on standard error |
| `first_problem` | the first problem the decode met, or `null` |
| `verdict` | `clean`, `lossy` or `faulty`; `failed` for a run or a member that failed |
| `exit_code` | 0 or 7; 4 only for an object output with a declared loss; 2 for a failure, and 141 where the receiver closed standard output. A run that failed has [a document of its own](exit-codes.md#a-run-that-fails), without most of these fields |
| `clipped` | only where `--sample-format` makes integers of floats, in a channel decode or a render, also where nothing was clipped ([its fields](output.md#sample-formats---sample-format)) |
| `above_full_scale` | only in a render to floats: the samples above full scale, which are kept, with the fields of `clipped`; `gain_db` is the gain that brings the peak under full scale |
| `delivery` | the [state of the output](exit-codes.md#the-state-of-a-delivery) |

A `finding` is one of the findings the checks of `verify` list in full: the
first twenty of each rule, every one of them counted in `findings` all the
same.

The timing warnings of a TrueHD stream (`timing.same_rate_jump`,
`timing.missed_output`) are `finding` events here. The JSON report of an
object or render output has no such list and counts them in `timing_warnings`,
which is there only when there are any. The `--events` log of those outputs
does not carry them; standard error does.

## Samples to standard output

`--format pcm` writes the samples as a headerless file of the same decode
holds them: interleaved, little-endian, 24-bit integers for TrueHD and MLP,
32-bit floats for AC-3 and E-AC-3. The bytes are the bytes of the file.

`--format wav` writes a classic RIFF header and then the same samples. The
`fmt ` chunk is the one a WAVE file of the decode has: extensible, with the
channel mask. The length of the stream is not known when the header goes out,
and a pipe cannot be gone back over, so the `RIFF` size and the `data` size are
both `0xFFFFFFFF`, which says "unknown length", and the `data` chunk runs to the
end of the stream. Samples that are floats have a `fact` chunk between `fmt `
and `data`, as a WAVE file of floats has, whose count of samples is
`0xFFFFFFFF` too ([`output.md`](output.md)). There is no `JUNK` chunk to
become `ds64` and no RF64. The header is 68 bytes, 80 for floats; a WAVE file
of the same decode has a longer one, and its samples are the same bytes.

The `0xFFFFFFFF` in `fact` is not a value the WAVE format sets aside for
"unknown" (RF64's `fact` says it, for a count kept in `ds64`); it is the
count a stream cannot know, said as the sizes say it. Read back in round 11
with FFmpeg and SoX 14.4.2, both read every sample of such a stream of
floats, FFmpeg exactly and SoX as it reads any file of floats
([`output.md`](output.md)); neither took the count at its word. A reader
that does takes the stream for about 4.29 × 10⁹ samples of each channel, as
it would take the `data` size, so it is no worse off than with the header
of 68 bytes.

Not every program reads such a header. FFmpeg and SoX take the data chunk as
running to the end of the stream; others stop at four gigabytes, refuse the
file, or take the size at its word. Nothing is promised of any player or
container: a receiver that has to know the length is to be given a file.

`--sample-format` applies to standard output as to a file: the samples are
converted as they go out, by the rule of [`output.md`](output.md), and the
header of `--format wav` says the format written. `--format caf` and `w64`
cannot go to standard output: each states its sizes in a header written when
the file is closed, and `-o -` with either is refused (exit 2). Nor can
`--split-mono`, which writes a file of each channel.

`--format damf` and `--format adm` cannot go to standard output. A DAMF set
is three files and an ADM BWF file has its chunks written when it is closed,
both by going back over what was written; `-o -` with either is refused (exit
2) in a sentence that names the format. Both take `-` as their input, and
read it once (below).

An ADM BWF file has no form a writer can send down a pipe in one pass. The
`axml` chunk describes every block of every object, so it is known at the end
of the stream; written before the samples it needs the whole stream first,
and written after them it needs the size of the `data` chunk, which is the
length of the stream. Measured with Dolby's tools (round 10, DEE 6.5.4
`atmos_info` and the Conversion Tool 2.1.2, on oadec's file of the authored
scene): a `data` chunk of size `0xFFFFFFFF` with `axml`, `chna` and `dbmd`
after it, which is what such a writer would make, is refused by both
("missing 'chna' chunk"). They read a file whose RIFF size alone is
`0xFFFFFFFF`, and one with the three chunks before a `data` chunk of size
`0xFFFFFFFF`, as they read the file oadec writes; neither can be written
without holding the stream or its samples whole. So the ADM output stays a
file.

A terminal is not a receiver of samples: `-o -` with standard output on a
terminal is refused (exit 2), as `-` is with standard input on a terminal.

## Object outputs from standard input

*Round 10.* `decode --format damf -` and `decode --format adm -` read standard
input once, as it arrives, and write their files as a decode of the file
would:

```text
mkvextract tracks input.mkv 1:/dev/stdout | oadec decode - --format damf -o film
```

Before, standard input was taken into memory whole and then read as a file, so a
film held its whole stream in memory. The files written, the loss report, what
is said on standard error and the exit code are those of the decode of the file;
a test holds it on every object fixture, with and without `--warp-mode`, and a
stream longer than the memory a decode is allowed (`cli_stdin.rs`).

An E-AC-3 stream is decoded to objects in one pass. The CRC policy is the same
as from a file. With the default policy, a damaged carrier contributes the
duration of its resolved slot without updating object metadata. The decoder
keeps a sample count for unresolved initial cores and can wait for a usable
channel layout before opening the output. Once usable JOC and Object Audio
Metadata arrive, it writes silence for the recovered prefix, then fades in
over one block.
See [E-AC-3 CRC handling](eac3.md#a-frame-with-a-failed-crc) for the wait bound.
A TrueHD stream takes its programme (the bed and the number of objects) from
the major sync, as from a file. The checks of `verify`, which a decode of a
file runs over a second read of the file on a thread of their own, are given
the bytes the one pass reads instead, in pieces of 256 KiB through a queue of
16 (4 MiB), and frame them on a thread of their own as they would frame the
file; the decode waits only when the queue is full. Until round 11 they were
lent the access units of the pass one at a time, through a queue of 1024
units, and the two threads spent more time waking each other than checking:
the first 400 MiB of a TrueHD film to DAMF from a pipe took 12.4 s with
0.13.0 and 10.7 s with the bytes handed on (eight pairs of runs taken in
turn), and 25% less processor time.

Memory of a whole film, the peak of the private bytes of the process (round
10): a TrueHD film of 2.6 GB decoded to DAMF took 12.8 MiB from a pipe, where
it took 2 527 MiB before, and 33.7 MiB from the file, whose checks read it a
second time; an E-AC-3 JOC film of 0.6 GB took 20.1 MiB from a pipe, where it
took 600 MiB before, and 20.0 MiB from the file. To ADM BWF the same films
took 33.1 MiB (TrueHD) and 20.3 MiB (E-AC-3 JOC) from a pipe, where they took
2 527 and 600 MiB before, and 33.8 and 20.3 MiB from the file. The files
written from the pipe were the bytes of those written from the file, and so
was the loss report. These are the figures of round 10. Since round 11 the
checks beside a TrueHD decode from a pipe are handed its bytes, and it takes
about 28 MiB (below); since round 22 a decode of a TrueHD file takes about
8 MiB more than it did, as its checks open the file before the decode begins.

**What is held.** Nothing of the stream is held but the units being decoded,
with one exception: the object output of a TrueHD stream reads its first
payloads before its files open (`docs/oamd.md`). Its first payload, whose
columns are judged against the major sync, is looked for in the first
second of the stream (1200 access units); with `--warp-mode stream` or
`--trim-mode stream`, the defaults since round 10, its first whole payload
too, the first whose elements all fit their declared sizes, from which the
header is written when the files open. A file is read ahead for them in a
pass of its own, for the whole payload to the end of the file. On a file
without a whole payload in its first 1200 access units the pass ahead reads
the rest of the file once. A stream read
once holds the units that pass reads and the decode takes them after it, so
nothing of the stream is read twice and nothing is lost: the first second at
most, and while it looks for the whole payload at most the first 64 MiB of
the stream. The 64 MiB are of memory: the bytes of the units held, and for
each unit what keeping it takes besides, its place in the list of units held
and the allocation of its bytes (about 200 bytes), so that a stream of
very small units is held within them too, a little less of the stream than
64 MiB of bytes where the units are of ordinary size. When no whole payload
is in them, the files are opened with the default mode and no trim
configurations, after the note `no whole Object
Audio Metadata payload in the first 64 MiB of a stream read as it arrives`;
the decode of the file would have looked further, and only then can the two
differ: in the warp mode and the trim configurations the header declares,
and so in the bytes of the header (the `.atmos` file, or the `dbmd` chunk of
ADM BWF), and in the counts of `warp-mode-dropped` and
`trim-config-dropped` that the loss report gives against it. Neither kind is
a declared loss, so the exit code is the same (`docs/exit-codes.md`); the
audio and the events are the same too.

The metadata events of a DAMF set wait until the audio has come to them, so
that one past the end can be left out. A payload can place its events up to 87
seconds ahead, and any number of them, so no more than 1 048 576 events wait at
a time, of at most 64 bytes each. A stream that goes over that ends the run as
a failed write of the `.atmos.metadata` file does (exit 2, the set taken back;
[`output.md`](output.md)), and the error says how many wait and for which
sample. A library caller that never tells `DamfWriter` of its frames is not
held to it: its events wait until the set is closed.

`--joc-tap` (hidden, a measurement of the JOC decode) runs a second decode of
the stream, so with it standard input is still taken whole. A stream that
begins with channels alone is refused by it; with `--joc-tap-leading-channels`
(hidden) it begins at the first frame, as the reader below does under
`leading_channels`.

## A render from standard input

*Round 11.* `decode --render LAYOUT -` reads standard input once, as it
arrives, and writes the file a render of the file writes (an E-AC-3 stream
that begins with channels alone is held up to its first objects, 64 MiB of it at
most: [`joc.md`](joc.md#where-the-objects-end)):

```text
mkvextract tracks input.mkv 1:/dev/stdout | oadec decode - --render 7.1.4 -o film-714.wav
```

A render is the object decode with the renderer behind it, and what is
said above of an object output from standard input holds of it, with a
difference of the warp mode. A render to 5.1, 2.0, 5.1.2 or 5.1.4 follows the
stream's warp mode, which it reads, as `--warp-mode stream` does, from the
first whole payload, looked for in the first 64 MiB of a stream read once;
where none is in them, the render reads the stream as warping after the note
`no whole Object Audio Metadata payload in the first 64 MiB of a stream read
as it arrives`, where the render of the file would have looked further and
might have followed another mode. The two differ in one place more: where the
first 64 MiB of an E-AC-3 stream are damage and channels alone come behind
it, before the first objects, the render of the file plays them and that of a
stream read as it arrives has silence in their place. It says so, as an
object output does, with the number of the frame groups, and the damage has
made the exit code 7 already. A render to the other layouts uses no warp mode
and looks for none: of a TrueHD stream it holds the first second at most,
while it looks for the first payload.
Before, standard input was taken into memory whole and then read as a file.
But for these two places the files written and the exit code are those of the
render of the file; a test holds it on both object fixtures and every target, and on a stream longer
than the memory a decode is allowed (`cli_output.rs`, `cli_stdin.rs`).

Memory of a whole film, the peak of the private bytes of the process (round 11):
a TrueHD film of 2.6 GB rendered to 7.1.4 took 9.9 MiB from a pipe, where it
took 2 524 MiB before, and 30.9 MiB from the file, whose checks read it a second
time; to 5.1 it took 9.7 MiB from a pipe, 2 524 MiB before, and 30.7 MiB from
the file. The files written from the pipe were the bytes of those written from
the file. Once the checks were handed the bytes of the pass rather than its
units (*Object outputs from standard input*, above), the same renders took 28.0
MiB (7.1.4) and 27.6 MiB (5.1) from a pipe, and 30.7 MiB from the file (about 8
MiB more since round 22, as above); what is held for the checks is their queue
of 4 MiB and a read of 4 MiB of their own.

Time, the first 400 MiB of the same film (round 11, ten to sixteen pairs of
runs taken in turn): a render from a pipe took 0.95 to 1.00 of the wall time
of 0.13.0's, which took the pipe into memory whole first, and about 4% more
processor time.

## A layout that changes

The channels or the sampling frequency of a stream can change in the middle
of it: a TrueHD stream at a major sync, an E-AC-3 programme when a dependent
substream comes or goes, and an AC-3 or E-AC-3 stream where a sound frame of its
independent substream says another sampling frequency. A receiver of headerless samples cannot be told that
the width of a sample changed, so a decode to standard output never changes it
silently. `--on-layout-change` says what is done:

- `stop`, which a decode to standard output does when the option is absent:
  the samples end at the unit that changed, the change is said on standard
  error and in the report (`config_change`, with the unit and its byte
  offset), and the run exits 7.
- `fixed`: the output keeps the layout of the first unit where the codec
  offers it. An E-AC-3 programme writes silence in the channels a frame group
  does not carry, as a decode to a file always has. The change is still a
  fault and the run exits 7. No layout holds two sampling frequencies: where
  that of an AC-3 family stream changes, the output ends as under `stop`,
  exit 7. A TrueHD decoder has no such layout, and a TrueHD
  stream refuses `fixed` (exit 2).
- `split`, to a file only (`-o -` refuses it, exit 2): the decoder follows
  the change, and the samples after it go on in a file of their own with a
  header of their own. The first part is the file named, `OUT.wav`; the
  second is `OUT.002.wav`, the third `OUT.003.wav`, and so on (`OUT.002`
  where the name has no extension). The report lists them under `parts`, in
  order. A change the decode followed is not a fault by itself, and the run
  exits as the same decode without the change would; what judges it is in
  [`exit-codes.md`](exit-codes.md#a-decode-to-standard-output).

  `split` has no upper limit: every change the decode follows begins a new
  part (or a new set of an object output, below), so a stream whose layout
  changes at every unit makes a part of every unit, and with `--split-mono`
  a file of every channel of each. The bytes written grow with the stream,
  as the decode does; the count of files grows with the count of changes,
  which the stream decides. No option caps it in this release.

A decode to a file does what it always did when the option is absent: a
TrueHD stream ends its output at the change, and an E-AC-3 one keeps its
layout. Since round 19 an AC-3 family stream ends its output, of samples or of
objects, where its sampling frequency changes, exit 7 ([`eac3.md`](eac3.md)).
An object output takes `split` alone (below); `stop` and `fixed` with it, and
any of the three with `--render`, are refused (exit 2).

### An object output that splits

`--format damf` or `adm` of a TrueHD stream with `--on-layout-change split`
(round 11) writes a set for each configuration of the object presentation,
with no upper limit on their count (above; a set is the three files of
DAMF or the one ADM file, and a loss report under `--loss-report`), as
`split` writes a part of samples: the first set is the one named,
`OUT.atmos` and its two files (`OUT.wav` for ADM), the second `OUT.002.atmos`
(`OUT.002.wav`), and so on. A set begins where the configuration changes, or
the channels of the presentation under one configuration, and each is what a
decode of its part of the stream alone writes: its header declares its own
programme, its events are timed from its own start, and its warp mode and
trim configurations are those of the first whole payload of its part. With
`--loss-report FILE` each set has a ledger of its own, its counts and its
samples from its own start: the first set's is `FILE`, and the others' are
named as the sets are (`losses.002.json` after `losses.json`).

Three sets are not quite what their part alone writes. A set after the first
has its first whole payload looked for in the units held from its change, up
to 64 MiB, over a file as over a stream read as it arrives; the part alone,
as a file, would be read to its end for it. Where none is in them, the set
opens with the default mode and no trim configurations, after the note `no
whole Object Audio Metadata payload in the first 64 MiB of the set`. A set
that begins at a change of the channel count only the decoding shows (a
restart header in a later block of a unit) opens without a pass ahead, with
the default mode and no trim configurations, and says so. And a set that
begins at a unit without a major sync, where the channels change between
two, is laid out by the last major sync before it; its part alone would not
start with a major sync and would be refused.

A change to a configuration without the presentation (a stretch of the
stream that carries no objects) ends the set there, and the change that
brings the presentation back begins the next one; nothing is written of the
stretch between. Each split is said on standard error, with its access unit
and byte offset, after the summary of the set it ends:

```text
DAMF: 96000 frames x 21 channels (0:00:02.000) in out.atmos.audio
split at access unit 2400 (byte 546456): the presentation is not in the configuration from there; the next set begins where a change brings it back
DAMF: 96000 frames x 21 channels (0:00:02.000) in out.002.atmos.audio
```

The notes a later set opens with are prefixed with its name (`set
out.002: note: ...`); what the decode says as it goes, of any set, is not.
A change to a presentation the decode has but whose major sync declares a
programme no set can be laid out by (its channel count and its bed and
objects do not add up, or a reserved spatial format) ends the output there,
as without the option: a note says why, no set begins, and the run exits 7
(`stopped at access unit ...`, with the samples the sets wrote; the summary
counts and names what was written, not the unit decoded at the change). A
stream read as it arrives (`-` or a pipe) splits as a file does: the units from a change are held, up to 64 MiB, while a pass ahead
reads the first payloads of the set they begin, as the first set's are, and
the decode takes them after it. The verdict is the one `split` gives samples:
a change the decode followed is not a fault by itself, and every other rule
still counts ([`exit-codes.md`](exit-codes.md#a-decode-to-standard-output)).
Without the option the object output ends at the change, as it always did.

#### The parts of an E-AC-3 programme

`--format damf` or `adm` of an E-AC-3 stream with `--on-layout-change split`
(round 20; refused before, exit 2) writes a set for each part of the programme
that has objects, named as above:

```text
oadec decode in.ec3 --format damf --on-layout-change split -o out
```

A set begins where objects begin, or become others ([`joc.md`](joc.md#where-the-objects-end)
says what makes them others), and ends where they end. A part of channels
alone is in no set: it has no objects to write, the run says how many frame
groups that were, and `--render` or a decode to samples has their sound. Each
set begins at its own time 0. Where that is in the stream is said with the
summary of the set, and is in the report as `stream_start` of each of
`object_output.sets`: the frame group, the byte it begins at, and the sample.

```text
DAMF: 12032 frames x 25 channels (0:00:00.251) in out.atmos.audio
the set begins at frame group 3 (byte 4608), sample 4608 of the stream (0:00:00.096)
split at frame group 11 (byte 18944): the JOC objects end, and the channels go on alone
```

A set is what its own frames alone decode to, but for its first 1,215 samples,
which can hold what the filter banks had of the part before it, and for the
sequence of the dither, which runs on. The parts are laid out one by one as
they come and nothing is held, so a file, a pipe and a track of a Matroska or
MP4 file give the same sets. A pipe is not read ahead. A file that begins with channels
alone is read a second time up to its first objects, for its metadata alone, so
that one without any is refused before anything is decoded
([`joc.md`](joc.md#where-the-objects-end)). The loss reports are named as those
of a TrueHD stream are. A stream in which one set of objects lasts from its
first frame to its last gives the one set it gives without the option.

A change that was followed is no fault by itself, and neither are the channels
in no set: exit 0 where nothing else is wrong. A change of the sampling
frequency ends the output, as without the option: partial, exit 7. The hidden
`--joc-tap` is of one output and is refused with it (exit 2).

A TrueHD decoder that follows a change decodes the unit of the change once,
with the new configuration, and starts every substream again there, as at
the start of a stream ([`truehd.md`](truehd.md#a-change-of-configuration)).
An E-AC-3 programme that follows one gives each frame group the channels it
was coded with ([`eac3.md`](eac3.md)). Two E-AC-3 streams laid end to end are
not one stream whose layout changes: the decoder of the dependent substream
holds a frame of the first stream back, and at the join a frame group can
come out with a layout neither stream has and a frame that never comes out,
which is a fault. A programme whose dependent substream comes and goes inside
one stream splits clean, and so do two streams of different sampling
frequencies: at a change of it the decoders are finished and new ones begin, so
that no frame is held across the join and each part is what its stream alone
decodes to.

Where a dependent substream joins or leaves a programme cleanly, the change is
told at the first frame group with the new layout, and with `stop` every group
before it is written. A stream cut inside its last frame group, which loses the dependent
substream of that group, has changed its channels by the same count.

## A receiver that closes the pipe

A receiver may stop reading before the samples end, as `head -c` does. The
decode then stops writing, says in one line on standard error how many bytes
went out, and exits **141**, the status a shell gives a process that `SIGPIPE`
ended: a script that already lets `head` close a pipe early lets `oadec` do it
too. What the receiver read is a correct beginning of the samples. Windows
reports the closed pipe in more than one way depending on who held the other
end (`ERROR_BROKEN_PIPE`, `ERROR_NO_DATA`, `ERROR_PIPE_NOT_CONNECTED`); each
of them is the same end of the run, and none is a panic or exit 2.

That is what was measured under Git Bash and with the pipes a program makes
for the processes it starts. Under the native pipeline of PowerShell 7 (7.6
measured) a receiver that closes early never reaches `oadec` as an error of a
write: PowerShell stands between the two programs, says itself that the pipe
is being closed (`ResourceUnavailable`), gives no exit code, and may leave
`oadec` blocked on a pipe it neither reads nor closes. It does the same to
any program, Git's `cat` among them. `cmd.exe` was not tried. Nothing is
promised of a shell that was not measured.

## How the decode is laid out

One thread reads the stream into pieces of 64 KiB and puts them in a queue of
16 pieces. When the queue is full the reader waits, so a receiver that reads
slowly holds the reading back and the memory of the run does not grow with
the stream. The decode takes the pieces in turn and frames them into access
units or syncframes. Whenever the queue is empty, what is waiting to go to
standard output goes out before the decode waits for more; and before a read
that fails ends the decode, what was read before it goes out, but for the
access unit the error cuts.

What tells the codecs apart is the first 64 KiB of the stream, all of it where
the stream is shorter: what a decode of a file reads of its head to do the
same. It is decoded as the rest of the stream is, once the codec is known.
Until then nothing goes out, neither where the decode waits for more nor
before a read that fails: a stream that breaks off with an error inside its
first 64 KiB gives that error and no samples.

A TrueHD access unit goes to the decoder and to the checks of `verify`, which
run on a thread of their own, in batches of 64 units and 1 024 units behind
the decode at most: the checks
are made on the units the decode reads, and on no copy of the stream. A unit
is told when its checks are in: its findings first, then what the decode said
of it, then its samples. So the samples, the report and the order of its
findings are the same on every run, whatever the threads did.

With `--threads N` a run of units is gathered before the decode comes to it,
so that other threads can read it ahead ([`truehd.md`](truehd.md#a-decode-on-threads)).
A queue that stays empty for 20 milliseconds is one the decode waits on: what
was gathered is then decoded as it would be without the option, and goes out.

In a TrueHD stream the units from one that arrives late to the restart header
that ends the place, 128 at the most, wait for that header
([`truehd.md`](truehd.md#after-a-loss)). `flush` does not hurry them, as what
is told does not depend on it; nothing waits elsewhere.

An AC-3 or E-AC-3 stream is checked by the pass that decodes it, as a decode
of a file has always been. Its syncframes are cut from the bytes as the reader
of a file cuts them, the reads of four megabytes it would make included, so
the frames, the bytes skipped and the sync errors are the ones `verify`
counts in the same bytes; nothing waits for those reads that does not depend
on them.

Under the default CRC policy a decode also keeps the place of a syncframe
whose header does not read
([`eac3.md`](eac3.md#a-syncframe-whose-header-does-not-read)), from a file and
from a stream by the same code, so there its counts of a damaged stream can
differ from those of `verify`. Such a place is judged once the bytes the
judgement depends on have arrived, or the stream has ended: the syncframe and
the one after it as a rule, and the length of the damage, at most 4 MiB, where
the bodies are overwritten. The result does not depend on the pieces the
stream comes in. A sound stream waits for nothing it did not wait for.

## Every presentation in one pass

`decode -p all -o OUT.wav` decodes every presentation a TrueHD stream
carries, each to a file of its own: `OUT.p0.wav`, `OUT.p1.wav`, and so on
(`OUT.p0` where the name has no extension). A presentation that is a copy of
the one under it is not written: it is that one. Each file holds the bytes
`decode -p N -o` of its presentation writes, and each presentation is judged
as that decode judges it, with its summary and its verdict on standard error;
the run exits with the worst of them. The substreams are decoded once for all
of them ([`truehd.md`](truehd.md#several-presentations-in-one-pass)).

It writes samples to files, and conceals what it cannot read, as `decode` does
by default. So it refuses (exit 2): an object output, `-o -`,
`--on-layout-change`, `--start`, `--on-error stop`, `--programme` and the
options of an object output or of an AC-3 or E-AC-3 decode. An AC-3 or E-AC-3
stream has no presentations: its decode to samples refuses `-p`, and an object
output or a render of it takes `-p 3` alone.

With `--json` or `--report` it reads the stream once, as a stream, and
reports every presentation as `decode -p N --json` reports it (*The report
of every member*, below); the files are the same bytes.

## Every programme in one pass

`decode --programme all -o OUT.wav` decodes every programme an AC-3 or E-AC-3
stream carries, each to a file of its own: `OUT.g0.wav`, `OUT.g2.wav`, and so
on, by the id of the programme's independent substream (`OUT.g0` where the
name has no extension). The letter is `g`, for the group of an independent
substream and the dependent substreams after it, because `p` is the
presentation's. Each file holds the bytes `decode --programme N -o` of its
programme writes, from the same stream, and is judged as that decode judges
it; a programme that begins late or ends early is as long as that decode's
file, and a stream of one programme gives the one file `decode` gives.

The stream is read once, from a file or from standard input: its frames are
found once, and each frame is handed once to the programme of the
independent frame it is or follows. Each programme has a decoder of its own,
with its own dependent substreams, dither, overlap, look-ahead, concealment,
layout and counts, so that nothing one programme carries reaches another:
frames of one programme that fail their check leave the others' samples as
they are. What the decode holds is bounded by the programmes and not by the
length of the stream.

It refuses (exit 2): an object output (the object programme is programme 0),
`-o -`, `--start`, `--on-layout-change`, `-p`, the options of an object
output and those of a TrueHD decode; a TrueHD stream has presentations and
refuses it. A programme keeps the layout of its first group, as a decode of
one to a file does. The exit code is the [combined
one](exit-codes.md#every-programme-and-every-presentation).

## The report of every member

`--json` (on standard output) and `--report FILE` of `-p all` and
`--programme all` write one JSON object:

```json
{
  "bytes": 1234567,
  "combined_exit_code": 7,
  "format": "E-AC-3",
  "programmes": [
    { "id": 0, "file": "OUT.g0.wav", "exit_code": 0, "verdict": "clean", "...": "..." },
    { "id": 1, "file": "OUT.g1.wav", "exit_code": 7, "verdict": "faulty", "...": "..." }
  ],
  "stream": "in.ec3"
}
```

`presentations` stands where `programmes` does for `-p all`. Every entry
holds every field of the report of the decode of that member alone, with the
same values, its `parts` naming its file; and `id` and `file`. `file` is the
name asked for. A partial output has another name, and an earlier file can still
be at the one asked for: open `delivery.files[].path` to read what this run
delivered. A member whose
decode could not go on has the verdict `failed`, exit code 2 and its
`error`. Syncframes concealed for a failed CRC that no programme's report
counts are counted in `unassigned_crc_syncframes`, beside `programmes`, and
weigh as a 7 in the combined exit code. The entries are in ascending order of
id whatever order the stream first carries them in, the keys of every object
in the order of their names, and the report holds no time: the report of a
stream is the same, to the byte, on every run. The
[decode report schema](schemas/decode-report.schema.json) covers this object
as well as the report of one decode.

`verify --decode` does not: it decodes each presentation on a thread of its
own, as it always did, because by the clock that is the faster
([`truehd.md`](truehd.md#several-presentations-in-one-pass)).

## Choosing a programme

`--programme N` on `decode`, `compare`, `info` and `verify` chooses the
programme of an E-AC-3 stream by the id of its independent substream; without
it the programme is 0, as before. A decode to standard output takes it too. A
programme the stream does not carry ends the run with exit 2 and the ids it
does carry, and nothing is written. A TrueHD stream and an object output
refuse the option (exit 2).

## Decorrelating the coupled channels

`--decorrelate` on a decode to samples, to a file or to standard output,
turns on the experimental decorrelation of the coupled channels of an E-AC-3
programme in 2/0, 3/2 or 7.1 ([`eac3.md`](eac3.md), "Decorrelation of the
coupled channels"). It is off by default, and a decode with it is not claimed
to equal Dolby's. With it, each independent frame waits for the
frame after it before it is decoded, so a decode to standard output writes
each frame group one frame later; what is written, the findings and where
they are, and the verdict are otherwise those of a decode without it. The
summary says what it did (`Decorrelation:`), and the report of `--json` and
`--report` says it in `decorrelation`: the programme, and for each outcome
whether it was applied, the reason where it was not, and the frames. An
object output, a TrueHD stream and `-p all` refuse it (exit 2).

## In a program

A program that embeds the engine has the same decode in
`oadec_engine::stream`: a `StreamDecoder` that is pushed bytes in pieces of
any size and writes into a `StreamSink`, and `decode_reader`, which reads a
reader on a thread of its own with the queue above.

The reports of a stream read once are `api::{info_from, verify_from,
oamd_from, emdf_from}`, beside the calls of a `Source`: each takes a name and
a reader. What they stand on is `oadec_engine::pipeline`: a `Pass` reads a
reader once and lends every unit to the `Stage`s it is given, in their order.
A unit is lent for one call and a stage copies what it keeps; the compiler
holds it to that.

### Object PCM and typed metadata

`oadec_engine::object_stream` is experimental, may change;
[what is kept](#what-is-kept-and-what-can-change) says how far. It reads TrueHD
presentation 3 or E-AC-3 JOC programme 0 on the caller's thread. Use it with a
raw elementary stream and an `ObjectSink`. Callbacks borrow their payloads and
PCM for the duration of the call, and the next read waits until the callback
returns. A receiver copies what it keeps; the compiler holds it to that. After
an error, whether of the sink, the reader or the decode, there is no further
callback.

`Opened` comes once and gives the rate and the bed, ISF and dynamic columns in
stream order. Units and groups are told of in their order. For each, its
`Finding` events precede its `Metadata`, which precedes any PCM the unit
releases. Findings can also arrive before `Opened`, including from input that
ultimately has no object programme. An E-AC-3 stream can begin with groups no
programme can be opened with, damaged ones and those behind them up to the first
whole payloads. Their time is silence. A payload of theirs that does not read, a
JOC payload that is not as long as it says, a substream that is damaged, a
dependent frame that does not decode, a metadata carrier that is concealed
though its checksum holds and, behind channels alone, a JOC payload that the
stream declares and does not have are told as `Damaged` of their own group. An
OAMD payload that reads is not, of another programme or not, nor where its
elements are of other sizes than they say. Groups of channels alone among them
are told once, with how many they were, where the objects come in.

`Metadata` carries each typed OAMD payload in source order with its container
offset and effective sample. A discarded TrueHD access unit duplicate
contributes no payloads. TrueHD column changes require metadata from an intact
Evolution extension. A payload of other columns from a damaged one, or a JOC
payload of another programme, is told as `Damaged` and is not the first the
reader holds the others to: those of this programme behind it are not. For
TrueHD at 88.2 or 96 kHz the effective sample uses an even container offset and
twice the OAMD sample offset. Use `ObjectConfig::block_offset_factor` to convert
decoded block offsets and ramp lengths to PCM samples. Each E-AC-3 group reports
its metadata carrier's CRC status. Concealment of the carrier leaves that group
without metadata. A carrier concealed because its header does not read has that
status too, and its bytes are told as a byte gap with the number of its own
group, before that status. An element size discrepancy is reported by `size_ok`.

The effective sample, `first_sample`, has the container offset in it already:
adding `container_offset` again is one offset too many. An OAMD block states a
`block_offset_factor` of its own, in steps of 32 samples. With `f` for the
factor of the configuration, a block and its ramp are at

```text
begin  = first_sample + 32 * block.block_offset_factor * f
length = block.ramp_duration * f
```

PCM blocks use interleaved signed 24-bit values stored in `i32`, clipped to
-8,388,608 to 8,388,607. The first sample of each block counts samples
delivered since the start of the call, the axis of every `first_sample`, and
`ObjectStats::samples` is what they come to.
The section number is always zero in this version. TrueHD timing events
report branches, duplicates and gaps on this axis, and gaps add no samples.
A gap of zero bytes is one that the clocks of a TrueHD stream or the JOC
sequence counter show, with the samples it lost where they are known: the same
lengths `verify` gives, each the shortest its count allows.
Other E-AC-3 byte gaps are delivered with the first frame group starting after them,
or after the final PCM if no group follows. JOC rows can arrive after the
group that describes them.

The `first_sample` of a finding is how many samples were delivered when it was
told. The place of a `Gap` is its `at_sample`: the first sample of the unit it
names, which is the `base_sample` of the metadata of that unit where it brings
any. For TrueHD the two are one number. For JOC `first_sample` is behind the
place, because the synthesis still holds samples of the groups before it, and
before `Opened` the silence the stream begins with is not delivered yet. Behind
the last unit both are the samples delivered: none where no programme was
opened, though a gap before it had a place further on. Before the unit at which
a JOC delivery stops, `at_sample` is where that unit would have begun, 256
samples past the last one delivered: the delay of the decoder, which a stop
takes off the end as a file decode does.

Damage is told and not muted. `oadec decode` mutes a burst after missing access
units of a TrueHD stream ([After a loss](truehd.md#after-a-loss)) unless it is given
`--on-burst keep`; this reader delivers what was decoded there, which can be
noise at full scale, and tells the loss as a `Gap`. A receiver that plays what
it is given has to decide for itself what it does behind a `Gap`, a
`MissedOutput` or a `Damaged`. A TrueHD unit that cannot be decoded is silence,
and is told as `Damaged`. A concealed E-AC-3 frame is silence in the channels
only it has, and is told as `Damaged` or as a concealed carrier. The objects go
on from the channels that were decoded, with the matrices of the group before:
a group whose core is sound is not silent because its carrier is concealed.
What a restart of the JOC sequence counter does to the objects is no damage but
part of making them, under the rules of `joc_compat`, as in a decode to files.

A call delivers one section. A configuration change completes pending audio for
the old configuration and returns `ObjectEnd::Stopped` with a typed reason;
`JocEnded` is the one where the JOC objects of an E-AC-3 stream end and its
channels go on alone. A programme that follows is not opened. Reading on into
it may come later, as an option that has to be asked for: the default stays one
`Opened` and a stop at the change. The last 1,217 JOC samples before a stop or
EOF are synthesised with silence after them and match a file decode cut at that
point. An input or sink error stops delivery at the point of failure.

TrueHD reports `MissedOutput` when a restart closes an interval with a late
unit, unless the restart is a jump that is told with the late unit in it, as
the `delivery_shortfall` of its `Branch`. If a late unit is still pending, it is
reported before `ConfigChange` or the final result. Its `first_sample` marks delivery when the report was
made, and the shortfall identifies the late unit.

`Complete` with `errors: 0` is not a conformance verdict. Use `oadec verify`
for conformance checks. `errors` counts every `Gap`, those of zero bytes among
them, and every frame said to be damaged, a dependent E-AC-3 frame that would
not decode among them: a stream with frames cut out of it cleanly can pass
`oadec verify` and still end with `errors` above 0. Decoder counters are
reported separately in `ObjectStats`.

##### Channels before the first objects

An E-AC-3 stream can begin with channels alone and have JOC objects later.
`--render` plays the channels up to there; this reader refuses such a stream
with `NoObjects`, unless it is asked for them:

```rust
let mut options = oadec_engine::object_stream::ObjectStreamOptions::default();
options.leading_channels = true;
```

The columns of `Opened` are then those of the programme and, behind them, an
`ObjectColumn::Channel` for each channel the objects are made of. A part with
fewer channels leaves the others silent. Of one that has more in dependent
substreams the independent substream is heard, which carries the whole sound,
and each of its groups is told as `Damaged`. The PCM has the sound of the channels
in those columns from the first sample on, with zeros in the columns of the
programme, and crosses over to the objects by itself, in the 256 samples from
the place where their metadata has them first. A receiver has three things to
do:

- play an `ObjectColumn::Channel` at its loudspeaker as it is. It has no id, no
  metadata, no trim and no bed distribution. The columns a payload describes,
  and its `matched_columns`, do not count it: a payload is of this programme
  where its `matched_columns` and its `object_count` are both the number of the
  columns that are no `Channel`. Any other stays off the timeline, which would
  take the programme of a first one that came before the objects and refuse
  theirs. The reader tells such a payload as `Damaged`, and those of the
  objects not;
- at the finding `ObjectsBegin`, which comes before the metadata that places the
  objects, forget what was said of the elements: `timeline.current.clear()`, no
  trims, no bed distribution;
- let the first state of each element from its `at_sample` on hold at once. The
  ramp from silence a renderer begins with would be a hole in the sound, as the
  channels go out in the meantime. In `oadec-render` this and the point before
  are `Renderer::begin_anew`, and the columns are `Renderer::add_channels`.

What is played so is the render of the stream. As without the option, a call
delivers one part with objects: where they end it stops with `JocEnded`.
Every channel of the independent substream before them has to be one the
objects are made of: 5.1 before objects made of 5.0 is not, for its LFE.
Where the channels come to another it stops with `Columns`, and a stream that
begins with one is refused with an error of decoding. So it is where a
channel the objects are made of has no loudspeaker among those of the beds.

The columns are known when the first objects are. Until then the syncframes of
such a stream are held and nothing is delivered, a finding neither: 64 MiB with
what is kept beside them, which is more than half an hour at 256 kb/s. Past that
the call returns `ObjectsTooFar`. Where all of that is damage and no channels
alone have come yet, it goes on as without the option: channels alone that come
then are silence, and told as `Damaged` where the objects come in. A stream of
channels alone is `NoObjects` once it has ended or is known to be one. A stream
that begins with objects is delivered as without the option and no later, and
TrueHD does not know it.

The reader sniffs up to 64 KiB before choosing the codec and bounds each
subsequent read to 64 KiB. It can deliver data before EOF once the framer and
decoder have enough input.

```rust
use std::io::Read;
use oadec_engine::object_stream::{
    decode_object_reader, ObjectEnd, ObjectError, ObjectEvent, ObjectSink,
    ObjectStreamOptions, SinkResult,
};

#[derive(Default)]
struct Meter {
    peak: u32,
}

impl ObjectSink for Meter {
    fn on_event(&mut self, event: ObjectEvent<'_>) -> SinkResult {
        if let ObjectEvent::Pcm(block) = event {
            for &sample in block.pcm {
                self.peak = self.peak.max(sample.unsigned_abs());
            }
        }
        Ok(())
    }
}

fn peak(reader: impl Read) -> Result<(u32, ObjectEnd), ObjectError> {
    let mut meter = Meter::default();
    let end = decode_object_reader(reader, &ObjectStreamOptions::default(), &mut meter)?;
    Ok((meter.peak, end))
}

assert!(matches!(peak(std::io::empty()), Err(ObjectError::NoObjects)));
```

#### A renderer of your own

[`object_render`](../crates/oadec-engine/examples/object_render.rs) is a whole
renderer over this reader, to begin one of your own from. It takes a stream to
7.1.4 as interleaved little-endian 32-bit floats, in the channel order it prints:

```sh
cargo run --release -p oadec-engine --example object_render -- input.thd output.f32le
```

It does what any renderer has to do with the three events, and at the finding
`ObjectsBegin` what is said of it above:

- `Opened`: an element of the panner for each column of the programme, in their
  order, with the id of `ObjectColumn::element_id`, behind them the
  [channels before the first objects](#channels-before-the-first-objects), for
  which the example asks, and the timeline of
  `ObjectConfig::timeline`: a new one at each call, on the clock of the PCM at
  88.2 and 96 kHz too.
- `Metadata`: the payload goes on that timeline, with its
  `base_sample` and `container_offset` and not its `first_sample`, which has
  the offsets in it already. The timeline gives each element's new state, the
  sample it begins at and the length of its ramp. An update that repeats the
  state of an element is no event: taken as one, it would begin a ramp under
  way again. A payload whose `matched_columns` says that it is of other columns
  than the PCM stays off the timeline, and so does, of an E-AC-3 stream, one
  whose `object_count` is not the number of the columns of the programme: the
  timeline takes the programme of the first it can and refuses every other. A
  TrueHD stream can describe more elements than it has columns, or fewer, and
  says so with its first payload. It takes none from a payload without an object
  element, nor from a first one that is broken (`size_ok` is false) and
  describes another number of columns: it refuses that one, and the next is the
  first. The reader counts each payload the timeline of the configuration
  refuses as damage. The trims and the bed distribution of a
  payload apply from its `first_sample`, and those of a refused one not at all.
- `Pcm`: the block is rendered as it comes. Its metadata was there before it.

The id of `element_id` is the one the events of the timeline have, and leads
from a column to them. It is no key of the column: the same channel of two beds
has one id, an object of an intermediate spatial format has none and neither has
a channel before the first objects, and from the 121st dynamic object on an id
can be that of a bed channel outside 7.1.2. What names a column is the
`ObjectColumn`.

The panner is `oadec-render`; another one takes its place behind the same
events. For an undamaged stream the output is held to that of
`oadec decode --render 7.1.4 --render-timing stream`: on TrueHD at 48 and
96 kHz and on JOC, however the input is cut, each loudspeaker within 2^-20 of
full scale at the peak and 2^-23 RMS, and silent where that is silent. A
TrueHD stream needs the option named, because `--render` has
[another timing](render.md#render-timing) by default. The example prints damage
and does not mute it. It renders what the reader delivers: of an E-AC-3 stream
that begins with a part of channels alone those channels and the objects behind
them, as `--render` does, and one whose objects end stops there.

The example exits with 0 for a stream rendered whole and without errors, and
else with 1: also where the output is whole and the stream has damage, which
the message says. An input that is refused leaves no file, and a file that is
there is not written over.

#### What is kept and what can change

While the module is called experimental, any release can change it. This is
what it is meant to keep, and what a change to it is measured by; it becomes a
promise when the word is taken away.

Kept as they are:

- the names in `object_stream`, the signatures of `decode_object_reader` and
  `ObjectSink::on_event`, and the type, meaning, unit and time axis of every
  field;
- what is said above of the callbacks, their order, the axis of the samples,
  the place of a payload, the damage that is told and not muted, and the one
  section of a call;
- the delivery under `ObjectStreamOptions::default()`: a new way to deliver is
  a new option, and its default is the old way.

Can be added in any release, so a receiver is written to pass over it:

- a variant of any enum, among them an event and a finding: match with a `_`
  arm;
- a field of any struct, and of a variant of `ObjectFinding` or of
  `ObjectEnd::Stopped`: match with `..`. The fields of `ObjectColumn` are an
  identity to compare, and stay;
- a method of `ObjectSink`, with a body.

Not promised:

- the words of `Damaged::reason` and of an error, and what `{:?}` writes;
- how many rows a block has, and how soon after its unit PCM is released;
- the samples to the last bit: a correction of the decoder changes them;
- the types that come from other crates of the workspace: `Oamd` and what is
  in it, `BedChannel`, `Branch`, `BranchConditions`, `TimingShortfall`,
  `OnCrcError`, `Timeline` with its events, its errors (`ProgramError`) and what
  its fields hold (`Program`, `WarpMode`, `LossLedger`, `TrimConfig`), and
  `JocCompat` with its rules.
  Their fields and variants are not held open, so an addition to one of them
  can break a receiver that names them all.

A change that breaks a receiver comes with a new minor version while the major
version is 0, and with a new major version after that, never with a patch
release. The changelog names it under "Breaking" with what to write instead.

### Auditing a DAMF set or ADM BWF

```sh
cargo run --release -p oadec-engine --example object_dump -- input.thd input.jsonl input.i32le
oadec decode input.thd --format adm -o master --loss-report master.loss.json
python tools/object_audit.py input.jsonl input.i32le master.wav --loss-report master.loss.json
```

The dump writes JSON Lines and interleaved signed 24-bit samples in
little-endian i32 words. Use fresh output paths. Either dump output can be
`-` for stdout, and the auditor accepts `-` for PCM on stdin. For DAMF,
pass the `.atmos` header with its two sidecars alongside it. The auditor
requires NumPy and reads the PCM in bounded batches. Use `--json` for
counts and the first 20 differences. Exit codes are 0 for a match with
exactly matching loss counts and ramp histograms, 1 for differences, and
2 for unreadable input, usage errors or an object reader that stopped at a
configuration change. The summary includes the object reader's source
error count. Use `--adm-interpolation real` when the
ADM writer used real ramps and `--fps` when the DAMF writer used a rate
other than 24 fps. Pass `--trim-mode none` when the DAMF writer used that
setting. It reports only mode-2 configuration losses in that mode. A
DAMF header with stream trims also reports later declarations it cannot
carry. The object stream starts at sample zero. The auditor
checks that origin against the output timestamps and against FFOA or the
BWF time reference when present. A TrueHD stream whose decode fills a timing
gap with silence always differs, since the reader adds no samples for the gap.
The reader does not mute a burst either: decode a TrueHD stream that lost
access units with `--on-burst keep` to compare it.
A gap the decode [leaves as it is](truehd.md#damaged-access-units)
makes no such difference.

The dump shares OAMD parsing and PCM decoding with OADEC. The Python
auditor independently reconstructs event values, parses the exported
containers and checks the writer and column mapping. A source code
resolved by the parser, such as reused gain, is dumped in its canonical
quantized form. A restatement with zero offsets and zero ramp can update
the current ramp without emitting an event when all other values agree.
The first ADM block initializes the object at its target with zero
interpolation. Its source ramp is excluded from the loss count.

The inspector holds the reconstructed metadata events and the ADM XML
tree in memory. A DAMF number has to be the shortest decimal of its
float32, which is what the writer prints; another decimal that rounds to
the same float32 is a difference. Omitted warp and
explicit `warping` carry the same mode. ADM block times are checked at
five fractional digits, where distinct source samples can have the same
printed time at high rates.

The audit checks the documented `dbmd` fields used for channel assignment
and warp mode. The tool names and opaque vendor bytes are outside its
scope, as are unknown container chunks, XML comments, and descriptive
tool, programme, content, pack, channel and track names. Report examples
are checked against observed loss sites. Their relative order and the
choice of example sites are outside the comparison.

## Machine-readable progress and delivery reports

`oadec decode INPUT --events FILE` and `oadec verify INPUT --events FILE`
write a UTF-8 JSON Lines log. Use `--events -` for standard output. Ordinary
text summaries then go to standard error. Standard output can carry only
one stream, so `--events -` conflicts with `--json`, `-o -` and
`--report -`. A named log requires a destination distinct from the input,
outputs and reports, and from a file any standard stream is redirected to.
It can be used with `--split-mono`, `--on-layout-change split` and
`--joc-tap`: the names those may write are checked first.

Every record has a `type` and a `seq` starting at 1. The `start` record
identifies the schema, oadec version, command and input. `progress`
records name the walk and count bytes. Streams from stdin omit `total`.
Updates are limited to ten a second, with a final byte count for each
walk. `warning` records carry the diagnostic kind and its severity
(`info`, `warning`, `error`, or `fatal`). The log writes up to 20 warnings
per kind, and per member where there are several, and counts the rest with
`warnings_omitted`, `omitted_kind` and `omitted`. Member-specific warnings
and errors carry `member.kind` (`presentation` or `programme`) and
`member.id`. `verify --max-per-rule` can lower the limit of 20.

Diagnostics use the IDs in the [conformance rules](conformance-rules.md)
and the names in the [loss report schema](schemas/loss-report.schema.json).
Render's `object_output.losses` can also contain `render-*` keys for
[unapplied render metadata](render.md#what-the-renderer-does-and-from-which-document).
The other warning kinds are `clipping`, `above_full_scale`, `layout_change`,
`declared_loss`, `integrity`, `missing_samples`, `suspect_samples` and
`warnings_omitted`. A `missing_samples`
warning, which `decode` alone writes, as it does the next, says where a part of the programme is missing in `missing`, as the
`delivery` lists it, and a `suspect_samples` warning says in `suspect` which
samples rest on missing access units and what was muted of them. An `integrity` warning has what the decode found wrong
where no other says why the run exits 7. Error kinds are `io`, `no_stream`,
`refused`, `error`, `member_failed` and `receiver_closed`. Error records
carry a message chain. The `finish` record carries
the exit code and ends the log; that of a decode also carries `delivery`,
the [state of the output](exit-codes.md#the-state-of-a-delivery), whatever the
exit code. A destination rejected before opening,
an interrupted process or a failed log write can leave no finish record.
Each line is flushed. If a write fails after the log opens, decoding
continues, the failure is reported once on stderr, and a successful
decode exits 2. An unsuccessful decode retains its exit code.
For a single-instance Windows named pipe, use `--events -` and connect
the receiving program to standard output.

`decode --json` and `decode --report FILE` also describe DAMF, ADM and
`--render` deliveries. These reports include the files written, whether
they carry audio, the input bed channel counts for each set, the bed
conformance setting, the timing of a render (`render_timing`), the dialogue
level of a TrueHD render where it is not -31 dB (`dialogue_level`: `db`, and
`applied`, which is false), the ADM profile status,
the render layout, the duration and counts keyed by loss kind.
`object_output.sets` lists the files, rate, channel count and samples
for each set. At the top level, `output.rate` and `output.channels` are
null when their values differ between sets. Use
`--report -` for a report on standard output; the summary in text then goes
to standard error. A named report also works with split object sets and with
`--joc-tap`, as long as it is none of the files the run reads or writes and
not inside the tap directory. Standard output holds one JSON document, written when the run
has ended, also where the two are given together and where the run fails
([`exit-codes.md`](exit-codes.md#a-run-that-fails)).

The schemas cover [event records](schemas/events.schema.json) and
[decode reports](schemas/decode-report.schema.json), of one delivery or of
every programme or presentation, or of a run that failed. New fields can be
added under the same schema version, so a reader passes over those it does not
know; a field that is taken away or changes its meaning raises it.

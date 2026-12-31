# MP4 input

The commands that read a TrueHD, AC-3 or E-AC-3 stream read it out of an MP4
file (`.mp4`, `.m4a`, `.mov`) as well, without a copy of the track:

```text
oadec info film.mp4 --tracks
oadec verify film.mp4 --track 2
oadec decode film.mp4 --format damf -o film
```

`crates/oadec-mp4` reads the track. What it gives is the elementary stream: the
samples of the track one behind another, which is what a decoder reads from a
raw file. It is a crate of its own, on the standard library alone, in the shape
of the [Matroska reader](matroska.md), and the second half of this page is about
it. It reads and does not write.

The boxes are those of ISO/IEC 14496-12, whose clauses are named below; clause
numbers are those of the 2015 edition. What a sample of AC-3 and of E-AC-3 is
comes from ETSI TS 102 366, annex F. That a sample of TrueHD (`mlpa`) is one
access unit is in the Common File Format of DECE, version 2.1, 5.6.3.1.1; what
else is said here of TrueHD was measured on the files of FFmpeg and of GPAC.
The code of no other reader was looked at.

## In the commands

A track of an MP4 file is read by the commands that read
[one of a Matroska file](matroska.md#which-command), from a file and from a
pipe, and refused by those that refuse it. An MP4 file is told by its first
eight bytes and never by its name. A file whose first box is an `mdat` of
183 MiB can begin with the very bytes of a raw E-AC-3 stream with a `bsid` of 12
to 14, which no stream was seen to have, and such an input is taken for the
file. What that page says of the commands holds here too; what is different is
below.

### Which track

`--track N` names the track by its `track_ID`. Without it the only track that
can be read is taken, or, where there are several, the only one of them that is
enabled: an MP4 file has no flag for a default track. Where that leaves none or
several, the run ends with the list of the audio tracks (exit 2).

In a report `default` and `uid` are null, since the file has neither, and
`container` has `format` (`"MP4"`), `unknown_boxes` and `edits` where a Matroska
file has `unknown_elements`, `stray_blocks` and `data_after_segment`.

### A file that is cut or damaged

A clean end and no damage leave the exit code to the stream.

| What the file has | What the run does |
| --- | --- |
| It is cut in the sound, or before a sample that is stated | the track ends there; the output is partial (`film.partial.wav`), exit 7 |
| A sample whose size is not that of the frames in it | the sample is given as it is and the track goes on; the output has its name, exit 7 |
| Any other damage before the end of the track | as a cut |
| Either of them before the first byte of the track | an error, exit 2 |
| A cut or damage behind a track that is whole by its tables | the output has all of the track and its name, exit 7 |
| Boxes of a type the format does not have there | a warning |

The last sample of a file without fragments is known from its tables, so a file
that lost only what is behind it has all of the sound. `end` in the report is
then `clean`, and `cut_at` or `damaged_at` has the place in the file. A box of a
version that is not known is an error before any sound (exit 2), and damage in a
fragment.

A file whose `moov` is behind the media data is read by its name and refused
from a pipe (exit 2). Which writers put it where: FFmpeg writes it last unless
it is given `-movflags +faststart`.

The text of `info`, `verify`, `emdf` and `oamd` has a line `MP4 file:` for what
is wrong with the file.

### The edit list

`elst` says which part of a track a player presents and when. **It is not
applied to the sound**: a decode gives every sample of the track, what is left
out at the beginning or at the end of the film too. The report has the list as
`edits`, and a run says on standard error what a player would do:

```text
the edit list of the track is not applied, and every sample is given: a player puts the sound off by 0.083000 s, leaves out the first 0.005333 s
```

A list that only moves the sound, empty stretches and then one part of the track
at its usual speed, moves the `timestamps` of the report with it: they are when
the sound is heard in the film. Any other list, one with two parts for example,
is told with a warning, and then nothing is said of where the sound lies. What
is left out at the beginning is counted from the first sample: in a track that
goes on from another part, whose times begin later than 0, a list that begins
with them leaves out nothing.

### Where the sound lies

The times of the samples are held against the sound as
[those of a Matroska file](matroska.md#where-the-sound-lies) are, the first of
each chunk and of each track run. They are written in ticks of the track, one
sample of the sound in most files, so a gap is known to the sample.

## What is read

- `Demux::probe` takes any `Read`, a pipe for example, and goes forward only.
  `Demux::probe_seekable` takes a `Read + Seek` and seeks over what it does
  not need. Both give the same bytes and the same errors. `is_mp4` tells such
  a file by its first eight bytes, never by its name.
- `tracks()` lists every track with its `track_ID`, kind, language, name, the
  four characters of its codec, the enabled flag, its edit list, and why it
  cannot be read where it cannot. The strings are the file's own and may hold
  control characters. The language is that of `elng`, or of `mdhd` where there
  is none or an empty one.
- `select(key)` takes the id and the codec of a track. A file that is opened
  again is asked for the same key, so that another track of the same id is not
  taken for the first.
- `TrackReader` is a `Read` of the track. `ending()`, `summary()` and
  `timing()` say how it ended, what was read and what its times are,
  `take_marks()` where in the file and when each run of samples begins, and
  `input_offset()` how far into the file it has come.

`moov` may stand before the media data or behind them, sizes may have 32 or 64
bits, and an `mdat` may go on to the end of the file. Sizes of samples are read
from `stsz` and `stz2` (8.7.3), offsets from `stco` and `co64`
(8.7.5). Fragments (8.8) are read with offsets that count from the `moof`,
from a stated place or from the end of the track fragment before, and with
defaults of `trex`, `tfhd` and `trun`, the nearest first. A file may have
samples in its tables and go on in fragments. Sample entries of the older
QuickTime versions 1 and 2 are read.

The two places that list samples, the tables of `moov` and the fragments, are
read into one form, and one check stands between them and the sound: a sample
is inside an `mdat`, and begins at the end of the one before it or behind it.
So no byte is given twice, and a track is never larger than its file.

### From a pipe

A pipe is read forward. `moov` has to come before the media data, or the file
is refused (`Error::MovieAfterMedia`) and has to be given by its name. The
sample tables of the audio tracks that can be read are held in memory, 16 MiB
of them at most; a track whose tables do not fit is listed, and refused when
it is selected (`Error::TablesTooLarge`), and takes no room from the tracks
behind it. That is some 55 minutes of TrueHD at 48 kHz, whose samples are 40 to
a table entry, and more than a day of AC-3 or E-AC-3. Fragments have no such
limit.

## What is refused

By name, and with nothing given out:

- **An encrypted track**: a sample entry of `enca`, or one of any type with a
  `sinf` in it, as the first or as any other. A fragment with the box that
  describes encrypted samples (`senc`, or the `uuid` that came before it) ends
  the track before it. No key is looked for.
- **Samples in another file**: a data reference (8.7.2) that is not to the
  file itself, or is missing. No name in it is looked at, and nothing is
  opened.
- **A compressed list of tracks** (`cmov`, `!mov`, `!mof`), or one of other
  files (`rmra`).
- **A chunk or a run that goes back or overlaps** the one before it, a sample
  that is not in the media data, one of no bytes, and a chunk of no samples.
- **A box twice** that may be there once. Which is meant is not known, and a
  second one could undo what the first is refused for. In a `trak`, or in what
  is in it, it refuses the track; in `moov`, for the whole file, it refuses
  the file; in a fragment it ends the track. This holds of the boxes that are
  read, and even where both say the same.
- **A track of two codecs**, by its sample entries. Two entries of one codec
  are read. Anything behind the entries an `stsd` says it has refuses the
  track.
- **A box of a version that is not known**: `mvhd`, `tkhd`, `mdhd`, `elst` and
  `tfdt` have fields of 32 bits in version 0 and of 64 bits in version 1.

What is wrong with one track is no matter to those beside it. Box headers that
are damaged, and tables whose number of entries is not what their box holds,
refuse the file wherever they are in `moov`, but for the sample tables of
tracks that are not audio. Those do not matter, also where the box that says
what a track is (`hdlr`) comes behind them.

## How a track ends

| What happened | What the reader says |
| --- | --- |
| The samples of the tables are read, and the file has no fragments | `Read` gives 0, `Ending::Clean` |
| It may have fragments, and the input ends between two boxes | `Read` gives 0, `Ending::Clean` |
| The input ends inside a box, or before a sample that is stated | `Error::Cut` with the offset |
| The input breaks the format | `Error::Damaged` with the offset and the fault |
| A sample is not what its size says | `Error::Damaged` that `resumes` |
| The input itself failed | `Error::Io` with its error |

An error met behind some bytes is given by the next read, so that no byte is
lost to it. An error that does not resume is given again to every further
read. Nothing is searched for behind damage: a fragment is not read when the
one before it could not be.

Without fragments the tables say how many samples there are, and a track that
has them all is whole. The rest of the file is walked nonetheless, and what is
wrong there is `tail` in the summary. A `moof` there is read like any other, and
one that is damaged ends the track with an error: a file that has fragments and
does not say so (`mvex`) is not whole by its tables alone.

**A file with fragments that was cut between two of them reads like one that
is whole.** Nothing in it says how many there were to be.

Boxes of a type a file does not have at its top are passed over and counted
(`unknown_boxes`). One can be a fragment whose type was damaged.

A track fragment that says it is empty (`duration-is-empty`) has no sound and is
passed over without a word: how long the gap is shows only in the time the next
one states.

### The size of a sample

A sample is held against the length its frames state:

- TrueHD: one access unit, whose length is in its first two bytes and is four
  bytes at the least. The first of the track has a major sync.
- AC-3: one syncframe (annex F.2).
- E-AC-3: syncframes one behind another, as many as it takes. One of them can
  be an AC-3 syncframe.

A sample that does not fit is told and given out as it is, and the track goes
on. Two neighbours that are wrong by as much, one two bytes too long and one
two bytes too short, leave the sound as it was: to stop there would lose what
is sound. `damages` counts the errors, so a track is whole only where it is 0.

## Times

They change nothing about the bytes. A time is a decoding time (8.6.1 and
8.8.12), in ticks of the track, with every step checked. `Timing` keeps the
first and the last one, the latest end, and the first 256 samples that have no
time or one that goes back, with a count of all. It does not grow with the
track. Behind samples without a time, a fragment that states none has none.
Composition offsets are not read; these codecs have none.

A `Mark` is given for the first sample of each chunk and of each track run:
its place in the track and in the file, its time and the timescale. Up to 4096
wait to be taken, and `marks_lost()` counts the others.

**The edit list is told and not applied.** `elst` (8.6.6) says which part of a
track a player presents and when, to leave out the first samples or to put off
the sound, for example. The bytes of a track are all of its samples, and
`Track::edits` has the first 64 entries, their number, and the timescale their
durations are in.

## Untrusted input

The input may be damaged or made to do harm. Nothing recurses: each of the
eight levels that are read is a place in the code. Sizes are checked against
the box around them, with arithmetic that cannot run over.

Memory is taken as the bytes for it arrive. No more is set aside ahead of them
than a page of a table, and of a box of at most 8 MiB the rest of it once
512 KiB are there. A process that reads a track holds 32 MiB at most, of a pipe
too and with every limit below reached at once (`tests/memory.rs`).

| Limit | Value |
| --- | --- |
| `moov` in memory, without the sample tables | 8 MiB |
| Sample tables held of a pipe, of all audio tracks | 16 MiB |
| Parts of the tables read at a time, of a file | 64, 64, 16 and 16 KiB |
| A `moof` | 8 MiB |
| Tracks, and `trex` boxes | 256 |
| Sample entries, and data references, of a track that is read | 64 |
| A sample | 16 MiB, passed on in pieces |
| A name, and the language of `elng`, as they are given | 4 KiB, 256 bytes |
| Edits, anomalies and marks kept | 64, 256, 4096 |

What is done with each class of broken file, before the first byte of sound
and after it. "Refused" is an error from `probe` or `select`; "damage" is
`Error::Damaged` from a read, behind which nothing more is read. The tests are
in `crates/oadec-mp4/tests/broken.rs` under the same numbers.

| | Class | Before | After |
| --- | --- | --- | --- |
| 1 | A size smaller than its header, past its parent, or none where one has to be | refused | damage |
| 2 | Boxes in boxes to any depth | passed over where they are not read, else refused | passed over |
| 3 | Numbers that run over: counts, places, offsets, times | refused; a time is an anomaly | damage; a time is an anomaly |
| 4 | Tables that contradict each other, or are longer or shorter than they say | refused | |
| 4 | A box of a version that is not known | refused | damage |
| 4 | A box twice that may be there once | the track is refused, or the file | damage |
| 5 | Chunks that overlap or go back, samples of nothing, samples outside the media data | | damage |
| 6 | A fragment without `tfhd` or `trex`, of a sample entry that is none, that says it is empty and is not, whose runs are not as long as they say or have flags that exclude each other | | damage; nothing of that fragment |
| 6 | A fragment before the media data of what is before it, or before `moov` | refused before `moov` | damage |
| 7 | Encryption, samples in another file, two codecs | the track is refused | damage; nothing of that fragment |
| 7 | A compressed `moov` or `moof`, or a `moov` of other files | refused | damage |
| 8 | Track id 0 or twice, more than 256 tracks | refused | |
| 8 | A name of any length, with anything in it | the first 4 KiB, as they are | |
| 9 | A timescale of 0 | the track is refused; in `mvhd` the file | |
| 9 | Times that go back, run over or are missing | | the sound as it is; an anomaly |
| 10 | An input that is cut | refused | cut |
| 10 | `moov` behind the media data in a pipe | refused: give the file by its name | |
| 11 | More metadata, larger tables of a pipe, a larger `moof` than the limit | refused | damage |

The fuzz target `mp4_demux` ([testing tools](testing-tools.md#fuzzing)) reads
each input as a pipe in pieces and as a file that seeks, holds the two to one
answer, and looks up every byte of a track in the input.

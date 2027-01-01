# Matroska input

The commands that read a TrueHD, AC-3 or E-AC-3 stream read it out of a
Matroska file (`.mkv`, `.mka`) as well, without a copy of the track:

```text
oadec info film.mkv --tracks
oadec verify film.mkv --track 2
oadec decode film.mkv --format damf -o film
```

`crates/oadec-mkv` reads the track. What it gives is the elementary stream: the
bytes `mkvextract` writes, and what a decoder reads from a raw file. It is a
crate of its own, on the standard library alone, and the second half of this
page is about it.

It is written from RFC 8794 (EBML) and RFC 9559 (Matroska). Section numbers
below are those of RFC 9559 unless they say otherwise.

## In the commands

A Matroska file is told by its first bytes, the EBML header, and never by its
name. One whose header is damaged is an error (exit 2), and is not looked
through for raw sound. The one stream that begins with the same four bytes and
is raw is one whose first access unit does: a major sync comes right after
them.

A file that cannot be opened is said to be that, with `--track` and without.

### Which track

`--track N` names the track by its `TrackNumber`, which is not the id
`mkvextract` counts by. Without it the only track that can be read is taken,
or, where there are several, the only one of them that is a default track.
Where that leaves none or several, the run ends with the list of the audio
tracks and what to write for each (exit 2). The same goes for a track that is
not there or cannot be read; the message has the reason. An input that is
neither Matroska nor MP4 refuses `--track`, and so does a command that reads no
track, whose help leaves it out.

`oadec info FILE --tracks` lists every track: number, codec, language, name,
UID, the default and enabled flags, and whether it can be read or why not;
with `--json` as one object. Language and name are the file's own words. On a
terminal their control characters are escaped, and a name is cut after 120
characters. In JSON the control characters from U+007F on, which JSON does not
have to escape, are replaced by U+FFFD.

The track that is read is said on standard error, and the reports call the
stream `film.mkv (track 2)`. With `--json` the reports of `info`, `verify`,
`au`, `emdf`, `oamd` and `decode` have it as `track`: what `--tracks` lists of
it, and in `container` what the file came to, its
[timestamps](#where-the-sound-lies) among it. Offsets and sizes in a report are those of the
track, as `mkvextract` writes it, but for the ones in `container`, which are
places in the Matroska file.

### Which command

| Command | A file | A pipe (`-`) |
| --- | --- | --- |
| `info`, `verify`, `au`, `emdf`, `oamd` | read | read as it arrives (`au`: TrueHD) |
| `info --tracks` | read | the head of the file is read, and no more |
| `decode` to samples, of every programme, of every presentation with a report, to DAMF or ADM, `--render` | read | read as it arrives |
| `decode -p all` without a report, `decode --joc-tap`, `compare`, `eac3-blocks` | read | the track is held in memory, and nothing else of the file |
| `thd-demux`, `repair`, `eac3-ecpl-inject`, `eac3-joc-config`, `eac3-joc-offset`, `eac3-fields` | refused | refused |
| `master-check` | refused: it takes a finished DAMF set or ADM file | reads no pipe |
| `rules`, `atmos-author` | read no stream | |

A track of an MP4 file is read by the same commands ([`mp4.md`](mp4.md)).

The commands that refuse a Matroska file write a raw stream again with some of
its bytes changed, take a dump of two streams apart, or say where in the file a
part of a frame is, for a tool that changes it there. None of that can be done
to a track where it is.

`eac3-fields` is the one of these that reads a pipe, and it looks at the first
bytes there too. A raw stream goes through.

A named pipe, a path that is no regular file, gives its bytes once. `decode` to
samples reads it as it reads `-`; for the other commands that read a Matroska
file the track, or the raw stream, is held in memory. `eac3-fields` refuses a
Matroska file there as well. The five commands that write files again or take
a dump apart open their input themselves, by its name, and are not to be given
a named pipe with a Matroska file in it: that it is one cannot be seen without
taking its first bytes.

A pipe is read forward, so a file whose `Tracks` comes after its clusters is
refused there (exit 2) and has to be given by its name. A command that reads
its file more than once opens it anew each time and looks for the track with
the same number and UID; a file in which that has changed is an error. A render
of an E-AC-3 track that begins with channels alone is one of these commands; of
a pipe it holds the track up to the first objects instead, 64 MiB of its own
bytes at most, whatever the file has beside them
([`joc.md`](joc.md#where-the-objects-end)).

### A file that is cut or damaged

A clean end and no damage leave the exit code to the stream.

| What the file has | What the run does |
| --- | --- |
| It is cut: the input ends inside an element | the track ends there; the output is partial (`film.partial.wav`), exit 7 |
| Damage that can be read past | the track goes on behind it; the output has its name, exit 7 |
| Damage that cannot be read past | as a cut |
| Either of them before the first byte of the track | an error, exit 2 |
| Elements the format does not have there, blocks of a track that is not in the list, data behind the end of the `Segment` | a warning |

This holds of every command, `info` too. A file that is cut inside its index
has all of its clusters, but nothing in it says so, and it is treated as any
other that is cut. Whether the last frame is whole is looked for at the end of
the track, and not in the last bytes of the file, which are an index or tags.

Whatever is said of such a run agrees: the exit code, `exit_code`, `verdict`
and `findings` of a report, the text of `info`, `verify`, `emdf` and `oamd`,
which has a line `Matroska file:` and does not end on `CLEAN`, and the log of
events. With `--json` nothing but JSON is written to standard output; a stream
of which nothing can be reported has the document that says so. `au` stops at the unit it was asked for, and says nothing of what lies
behind it (`not_reached`).

The findings of a report count the damage, and `container` lists the first 256
places of it, with their offsets in the file. An output is protected against
taking the place of the file itself, whichever track is read. Progress is
measured in the bytes of the file.

### Where the sound lies

A decode gives the sound of a track from its first sample to its last, one
after another. When it is to be heard is in the timestamps of the file, and a
file of samples does not have them. So a run holds the timestamps against the
sound and says where the two part. This is the sound's side of whether it is in
time with the picture: the picture itself is not looked at.

- **Where it begins**: the first timestamp of the track, with the
  `CodecDelay` taken off. A decode begins there, and not at the start of the
  film. A block without a byte has no sound, and its timestamp does not count.
- **A gap or an overlap**: the timestamps leave more time from one block to the
  next than there is sound in between, or less. A block that was taken out
  leaves a gap of its length. The next timestamp says whether the sound moved:
  it did where that one is on the new line, or further off the same way, since
  there can be a gap at each of two blocks. Where that one is in line again, or
  turns back and is on neither line, the first is counted as stray and is no
  gap and no overlap. The last timestamp of a track has none behind it. Where it
  leaves the line it counts as a gap or an overlap, whose `timestamp_ns` is then
  `last_ns`: nothing bears it out.
- **Drift**: what the timestamps run away from the sound little by little, the
  gaps and overlaps taken off, as they do where a clock was a little off.

They are written in steps (`tick_ns`): `TimestampScale` times the
`TrackTimestampScale` of the track, a millisecond in nearly every file. What
one timestamp and the next part from the sound by no more than that is
rounding, and a gap or an overlap is known as exactly as that. A drift counts
as one where it is more than a step for each stretch between two of them.

A clock can be off by more than a step from one block to the next: sound made
for film speed in a file at the speed of PAL drifts by 4 %, so 1.3 ms in a block
of 32 ms, and in timestamps much finer than a millisecond a thousandth is
enough. No unit of the sound is missing at a step that is shorter than one. So
eight of those or more, one after another, are drift where one straight line
goes past all of their timestamps, and past the ones right before them, by no
more than rounding. A gap of a unit or more in between is told as what it is.
Fewer of them, or at odd distances, are gaps and overlaps each. So are steps as
long as a unit, however even: the same is seen where every second block was
taken out. That is a limit in TrueHD, whose units are shorter than a
millisecond: where its frames are laced, such drift is told as gaps of a few
milliseconds. Of a block for each unit it is drift, since that is less than a
step at any speed. Another limit is a clock that leaves less time than the sound
takes: the step at a single missing unit is shorter than one there, so it breaks
the drift off, and can be told a block late behind a stray timestamp, with the
steps around it as overlaps. Nothing in the timestamps says why they run away:
some files have them a millisecond apart where the units are 0.83 ms, for a part
of a second, and that is drift too.

The sound of a TrueHD track is counted by its access units, found by the same
code that finds them for the decoder: units in damage that it passes over are
not there, and neither is one the track is cut in. A unit that stands twice at a
seamless branch, byte for byte, is counted twice, though a decode leaves the
second out ([`truehd.md`](truehd.md)): `sound_ns` is longer than what is decoded
by each of them, and where the timestamps of the file leave it out as well there
is an overlap of its length, or, where that is no more than a step, drift. A
timestamp is that of the unit that begins at the first byte of its block. The
frames laced behind the first have none of their own, and are counted
(`derived_frames`). So a gap before one of those is told at the next block. What
is missing between the first timestamp and the first unit that begins with a
block is a gap, also where the track begins with units that have no major sync
before them, as no decoder can begin there.

The sound of an AC-3 or E-AC-3 track is counted by the samples of its
syncframes, found by the same code as well, and not by the `DefaultDuration` the
file states. A dependent frame, and one of another programme than 0, sounds with
the frame before it and adds nothing. Programmes sound at one time, so it is
programme 0 also with `--programme N`; a track without it is not measured. A
frame whose header does not read is not there, though a decode puts silence of
its length in its place, so it is a gap here, also where it is the first of the
track. A frame the track is cut in is not there either. Where the first
timestamp is of a block that begins inside a frame, it may be the time of the
frame or of the one behind it, and what is within that frame is no gap.

Where the timestamps cannot be held against the sound, `why_not` has the
reason, and nothing is made up: there are then no gaps, overlaps, stray
timestamps, drift or length, not even of the part before, and only the blocks
are counted. The reasons are that

- no block has a timestamp. One more than 292 years from 0 does not count;
- the edit list of an MP4 file does more than move the sound once
  ([`mp4.md`](mp4.md#the-edit-list));
- fewer than two blocks begin with a unit, and others do not. One block alone
  is held against its unit, and has no drift;
- more blocks began than can wait before it could be told whether a unit begins
  at the first of them. In TrueHD 32 can. That takes some 70 bytes of a stream
  that was just begun or lost, so blocks of a byte or two. Those in bytes that
  are passed over do not wait. In a unit that has begun 1024 can, since its
  length may be wrong and the blocks units of their own; there are never more of
  those in 8 KiB, and what is beyond is counted in `unmatched_blocks`. In AC-3
  and E-AC-3 only a block that begins with a sync word waits, for up to 4 KiB,
  and 1024 can, which is more than there are syncframes in that.

None of this is a finding. It changes neither the output nor the exit code.
With `--json` it is `timestamps` in `container`, with the first 256 gaps and
overlaps and their places in the file, in the track and in the sound. As text
there are up to four lines on standard error, for where the sound begins, the
gaps, the overlaps, and the drift:

```text
timestamps: the sound begins at 0.083 s of the file
timestamps: 1 gap in the sound, 0.005 s in all; the first before 0.205 s of the file, at byte 98310
```

There is none where the sound begins with the file and goes on as its
timestamps say. A drift of up to 10 ms has no line either: it is in the report,
and too short to matter to who only reads the lines. Where nothing was
measured one line says why, `timestamps: not held against the sound, since`
the reason, but for a file without timestamps, and for an edit list, which has
a line of its own.

What is found does not depend on the number of threads or on how the file is
read. A run that stops before the end of the track says it of what it read.

### In the library

`Source::named` of `oadec-engine` gives the track as the source of any call,
and `Source::track` what was found of it and of the file, `timestamps` of it
where the sound lies. `verify` and
`metadata` say `clean` of the file too, and `info` of a `VerifyReport` has the
`track` of the command. The findings of a decode (`Pcm`, `Objects`) are of the
stream and of the file. The reports of a family (`api::emdf`, `api::oamd`,
`api::verify`) are of the stream; `ContainerTrack::note` adds to findings what is
wrong with the file, and is not called on those of a decode, which have it.

## What is read

- `Demux::probe` takes any `Read`, a pipe for example, and goes forward only.
  `Demux::probe_seekable` takes a `Read + Seek` and seeks over what it does
  not need. Both give the same bytes, and both read through one buffer of
  64 KiB.
- `tracks()` lists every track of the file with its number, UID, language,
  name, codec, default and enabled flags, and why it cannot be read where it
  cannot. The strings are the file's own and may hold control characters.
- `select(key)` takes the number and the UID of a track. A file that is opened
  again is asked for the same key, so that another track of the same number is
  not taken for the first. The number is the `TrackNumber`, not the id
  `mkvextract` counts by.
- `TrackReader` is a `Read` of the track. `read_stamped()` reads the same way
  and tells of every block as it begins where that is in the track and in the
  file, and its timestamp. `ending()`, `summary()` and
  `timing()` say how it ended, what was read and what the timestamps are, and
  `input_offset()` how far into the file it has come, which is what a progress
  display needs: a track is a small part of a film.

`SimpleBlock` and `BlockGroup`, all four lacings (section 10.3), track numbers
of any length, and a `Segment` or `Cluster` of unknown size are read. Of the
content encodings only header stripping is undone (`ContentCompAlgo` 3). A
track that is encrypted, or compressed with zlib, bzlib or lzo1x, is listed
and refused by name; it is no matter to the tracks beside it. So is a track
whose frames were stripped twice: section 5.1.4.1.31.2 has an order for that,
`mkvextract` 104.0 puts the bytes back in the other order and FFmpeg does not
put them back, so no reading of such a file can be relied on.

What is put back is limited to eight times what the block holds of the frame.
A header of 4 KiB before each of many frames of one byte would otherwise make
gigabytes out of a megabyte, all of it valid sound if the header is made for
that. What the frames of these codecs have in common at their start is a few
bytes, and they are far longer. A frame that breaks the limit is damage of its
block, so a track is never more than nine times what the file holds of it.

`Tracks` has to come before the first cluster in a pipe. In a file it may be
anywhere in the `Segment` a `SeekHead` leads to. A `Segment` of unknown size
ends where another file begins, so for a place behind the first cluster the
elements up to there are gone over first. What a `SeekHead` names in the next
file, or behind damage or an element longer than the file, which hide where this
one ends, is not read. Neither is what it names inside another element of such a
`Segment`, which a pipe does not find either. The same goes for `Info`. `Cues`,
`Tags`, `Chapters` and `Attachments` are passed over unread.

### An element that is there twice

Most elements may occur once in their parent (`maxOccurs` 1). A second one is
never taken instead of the first, nor the first instead of the second: which of
them is meant is not known, and a second one could otherwise undo what the
first is refused for, an encryption for example. There is one rule for every
such element that is read into memory:

- in a `TrackEntry`, or anywhere inside it, the track is refused by name
  (`Unsupported::Repeated`), whatever the element is and even where both say
  the same. The list shows what the last one says. The tracks beside it are not
  touched.
- in the EBML header and in `Info`, which are for the whole file, it is damage
  (`Fault::Repeated`).

`Info` and `Tracks` themselves may be repeated as copies; the first that is
found counts, and later ones are passed over. Two entries with one track number
refuse the file. A `Seek` is only advice, and what is at the place it names
counts and not what it promised. In a cluster a second `Timestamp`, or a second
`BlockDuration` in its group, counts for what follows it: they decide nothing
but timestamps, and no sound is dropped for them.

## How a track ends

| What happened | What the reader says |
| --- | --- |
| The `Segment` ended, or an input of unknown size ended between two elements | `Read` gives 0, `Ending::Clean` |
| The input ended inside an element that goes on, or before the end its `Segment` or `Cluster` states | `Error::Cut` with the offset |
| An element breaks the format | `Error::Damaged` with the offset and the fault |
| The input itself failed | `Error::Io` with its error |

An error met behind some bytes is given by the next read, so that no byte is
lost to it. Damage says whether it `resumes`: where the end of the block, or
of the cluster, was stated, the next read goes on there, and `damages` in the
summary counts it. Any other error is the end of the track, and is given again
to every further read. A clean end therefore means a whole track only when
`damages` is 0.

A block is passed on as it arrives. All of its frame sizes are checked before
the first byte of it is given out, but a block that the input is cut in has
given the bytes that were there; `frames` counts whole frames only. A stripped
header is given only when the input has at least one byte of its frame.

Three things are no error and are counted, because each can also be the trace
of a damaged byte: elements whose id has no place in a cluster
(`unknown_elements`), blocks of a track that is not in the list
(`stray_blocks`), and anything but padding behind the end of the `Segment`
(`data_after_segment`), such as a second file joined to the first, which is
not read.

`CRC-32` elements are passed over and not checked. The checksums of the codecs
cover the sound itself.

## Timestamps

They change nothing about the bytes. The timestamp of a block is

```text
(Cluster timestamp + block timestamp x TrackTimestampScale) x TimestampScale - CodecDelay
```

in nanoseconds (section 11.2), computed in 128 bits with every step checked,
and rounded once where `TrackTimestampScale` is not 1. `Timing` keeps the
first and the last one, the latest end (with `BlockDuration`, or
`DefaultDuration` for each frame), and the first 256 blocks whose timestamp
goes back, is missing or is out of range, with a count of all. It does not
grow with the track. Only the first frame of a lace has a timestamp. A gap
between timestamps is not looked for here: that takes the length of the coded
frames, which the reader does not know. The engine
[looks for it](#where-the-sound-lies).

When `Info` cannot be found, `timestamp_scale_ns()` is `None` and a tick is
taken as a millisecond.

## Untrusted input

The input may be damaged or made to do harm. Nothing recurses: each of the
seven levels that are read is a place in the code. No buffer is sized by a
length the file states. Lengths are checked against the element around them,
with arithmetic that cannot run over.

| Limit | Value |
| --- | --- |
| EBML header, `Info` and `Tracks` together | 8 MiB |
| A `SeekHead` that is followed | 64 KiB, two levels, 16 places |
| Tracks | 256 |
| `CodecPrivate` of the track that is read | 256 KiB |
| Bytes put back before a frame | 4 KiB, and 8 times what the block holds of it |
| A block of the track that is read | 16 MiB, passed on in pieces |
| Timestamp anomalies kept | 256 |
| Gaps and overlaps kept | 256 |
| Blocks that wait for a unit of the sound | 32 of TrueHD, and 1024 in an access unit that has begun; 1024 of AC-3 and E-AC-3, that begin with a sync word |
| Bytes held to find a syncframe behind others that are none | 5 MiB |

What is done with each class of broken file, before the first byte of sound
and after it. "Refused" is an error from `probe` or `select`; "damage" is
`Error::Damaged` from a read. The tests are in `crates/oadec-mkv/tests/broken.rs`
under the same numbers.

| | Class | Before | After |
| --- | --- | --- | --- |
| 1 | An id or a size that is not valid, or goes past its parent | refused | damage; on with the next cluster |
| 2 | An unknown size on anything but `Segment` and `Cluster` | refused | damage; on with the next cluster |
| 3 | An element where it does not belong, nested to any depth | refused at the first | damage at the first; on with the next cluster |
| 4 | Laces that do not fit their block | | damage; nothing of that block, on with the next one |
| 5 | Encryption, compression, two strippings, more than 4 KiB stripped | the track is refused | |
| 5 | A frame of less than an eighth of its stripped header | | damage; on with the next block |
| 5 | An element twice that may be there once | the track is refused; in the EBML header or `Info` the file | |
| 6 | A `SeekHead` that loops, leads out of the file or is damaged | passed over; refused if `Tracks` is not found | never read |
| 6 | An `Info` or a second `SeekHead` a `SeekHead` leads to, damaged or cut | passed over; the other places are still visited | damage or cut, where the track gets to it |
| 7 | `Void`, `CRC-32` and unknown elements of any size or number | passed over; refused as cut past the end of the input | passed over; cut past the end of the input |
| 8 | Track number 0 or twice, more than 256 tracks | refused | |
| 9 | `TimestampScale` 0 | refused | |
| 9 | `TrackTimestampScale` not above 0 | the track is refused | |
| 9 | Timestamps that go back or run over | | the sound as it is; an anomaly |
| 10 | An input that is cut | refused | cut |
| 11 | More metadata than the limit | refused | |
| 11 | A block above the limit | | damage; on with the next block |

The fuzz target `mkv_demux` ([testing tools](testing-tools.md#fuzzing)) reads
each input as a pipe in pieces and as a file that seeks, and holds the two to
one answer.

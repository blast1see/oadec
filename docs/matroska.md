# Matroska input

`crates/oadec-mkv` reads one TrueHD, AC-3 or E-AC-3 track out of a Matroska
file (`.mkv`, `.mka`) or out of a pipe. What it gives is the elementary
stream: the bytes `mkvextract` writes, and what a decoder reads from a raw
file. It is a crate of its own, on the standard library alone. The engine and
the `oadec` command do not read Matroska through it yet.

It is written from RFC 8794 (EBML) and RFC 9559 (Matroska). Section numbers
below are those of RFC 9559 unless they say otherwise.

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
- `TrackReader` is a `Read` of the track. `ending()`, `summary()` and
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
anywhere a `SeekHead` leads to. `Cues`, `Tags`, `Chapters` and `Attachments`
are passed over unread.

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
frames, which the reader does not know.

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

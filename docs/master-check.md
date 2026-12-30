# Checking a finished master

```text
oadec master-check film.atmos
oadec master-check film.wav --json
```

`master-check` reads a finished DAMF set or ADM BWF file and holds its parts to
each other: the header, the events and the audio of a set; the graph of ids, the
blocks and the audio of an ADM file. It needs no source stream, so it also
checks a master that was edited after oadec wrote it, or that another tool
wrote. It writes nothing.

Give it the `.atmos` file of a set. The two files the header names are looked
for in the folder of the header alone: a name that leads out of it, through a
link too, is not opened. The master is read from files, not from standard input.

It is worth running before an encode. Dolby Encoding Engine 6.7.0 took these
edits without a word, and coded the sound to another place: an object whose
events were left out, two positions of one object at one sample, and an event
past the end of the audio. Of an event with an ID the header does not have it
stopped with exit code 1, and left a file behind that is shorter than the
programme and has no other sign of it.

## Exit codes

- `0`: no error. There can be warnings.
- `7`: at least one error.
- `2`: not checked: a file could not be read, is no master, or has something
  this reader does not take (below).

See [exit codes](exit-codes.md) for those of the other commands.

## The three classes

An **error** says that the parts of the master contradict each other, or that
one is missing. A **warning** says that the master agrees with itself, and that
the encoder it is for may not take it or may read it in another way. The third
class is what **cannot be known** from the master alone; no finding says it,
and every report names it.

| Rule | Class | What it finds |
|---|---|---|
| `file.syntax` | error | a line of a DAMF file, or XML, that does not read; a field of the header, the `sampleRate` of the metadata, an attribute of an XML tag or a chunk of an audio file that is there twice: of a chunk the first is read; a `ds64` chunk that is not the first of its file |
| `file.value` | error | a value that is not one its field takes, or one that is missing |
| `id.duplicate` | error | two elements of one id |
| `column.missing` | error | a bed channel, an object or an ADM track UID without an audio column |
| `column.extra` | error | a column of the audio of a DAMF set that belongs to none |
| `object.no_position` | error | an object without a position from its first event on; of an ADM object, a block without a position, since each needs its own. A bed channel needs no event |
| `event.conflict` | error | two values of one field, for one element at one sample. Events of one sample that give different fields, or the same value, are sound |
| `event.beyond_end` | error | an event, a block or an ADM object at or past the end of the audio |
| `event.unknown_id` | error | an event of an ID the header does not have |
| `rate.mismatch` | error | another sample rate of the metadata than of the audio |
| `audio.format` | error | DAMF audio that is not 24-bit integers in a CAF file; an ADM file whose `fmt ` chunk is missing, too short or at odds with itself, or a track UID with another bit depth than the audio |
| `audio.size` | error | a chunk that says another size than it has, `-1` (a CAF file that was never closed) included; samples that are no whole number of frames |
| `bed.order` | error | bed channels of a DAMF set out of the order encoders take, or one of them twice, be it in two `bedInstances` |
| `adm.chain` | error | an ADM reference that leads nowhere, a file without a `chna` chunk, a `chna` entry that names another track or pack than the element, track UIDs of an object that are not one to one with the channels of its packs |
| `adm.overlap` | error | an ADM block that begins before the end of the one before it |
| `bed.not_712` | warning | a bed other than the ten channels of 7.1.2. By itself it is no error: a bed of LFE alone encoded as it should; of others an encoder left channels silent |
| `adm.gap` | warning | time of an ADM object that no block covers: ITU-R BS.2127 renders silence there |
| `adm.unreached` | warning | an ADM content, object or track UID no programme leads to, which is played with none; a file without a programme |
| `column.unused` | warning | an audio column of an ADM file that no track UID is on |
| `adm.bed_order` | warning | ADM bed channels on audio columns in another order than that of 7.1.2. The labels say which is which, so nothing contradicts |
| `event.order` | warning | an event after a later one of its element. Dolby's encoder sorted them, to the same output |
| `object.late_start` | warning | an object whose first event is after the first sample |
| `object.inactive_sound` | warning | sound in the column of an object while its events say `active: false` (below) |
| `fps.unlisted` | warning | a frame rate that is missing, or not one of those the Dolby tools list |
| `audio.absent` | warning | a DAMF set without its audio file, as `--metadata-only` writes it: the columns and the end were not checked |
| `audio.little_endian` | warning | a DAMF set whose CAF file says that its samples are little-endian (below) |
| `audio.profile` | warning | ADM audio other than 24-bit integers at 48 kHz, which the Dolby Atmos master ADM profile asks for |
| `column.shared` | warning | an ADM audio column that several track UIDs use |

**An object that is not active.** Dolby Encoding Engine 6.7.0 and Dolby Media
Encoder 4.0.1 do not read `active: false` of a DAMF set: the sound of the
object is encoded. `object.inactive_sound` therefore reads the column of the
object where its events say it is not active, and those stretches alone, and
gives the highest sample there. There is no threshold: anything but digital
silence is told, and whether a peak of -114 dBFS matters is yours to say. To
leave the sound out, make the column silent there. ADM files have no such field
in the profile.

**A block that is gone.** When a script that edits an ADM file deletes a block
and leaves the times of the others, the object is silent for as long as the
block was, and the file still agrees with itself: that is `adm.gap`, a warning,
and the exit code stays 0. If you edit masters, read the warnings too, and look
at each `adm.gap` that the master did not have before the edit.

**An event without an `ID`** is of the element of the event before it: Dolby's
Conversion Tool writes the ID once for events that follow each other.

**Little-endian samples.** The audio of a DAMF set is big-endian, as oadec
writes it, and a CAF file can say otherwise in its `desc` chunk; Dolby's
Conversion Tool 2.1.2 has written such sets. Dolby Encoding Engine 6.7.0 looks: of
one set in both byte orders it made the same E-AC-3 JOC file, byte for byte.
A tool that does not look reads noise.

**The common definitions of ADM**, those with a number up to `0FFF`, are not
in the file, and this reader does not have them: a reference to one is sound,
and an object of such a pack is not held to its channels.

**The time code of an ADM file** has five decimals, 10 µs. A block whose end is
no further than that from the next start is sound: at 48 kHz it is half a
sample. oadec up to 0.22.0 rounded the start and the length of a block apart
and wrote such ends. The report counts them (`rounded_ends`) and does not fault
them.

## What it cannot find

- **Exchanged audio columns.** When two columns of equal length change places,
  every part of the master still agrees with the others, and each sound comes
  out where the other should. The check has no finding, and neither has an
  encoder. Keep a hash of the columns you do not mean to change, taken at the
  source, and compare them after the edit.
- **Values that are valid and not meant**: a position, a gain or a time.
- **The frame rate of the picture.** The report says the one the header has;
  hold it to that of the project.

## What it refuses

The files are taken for untrusted. They are read as they come, the samples are
not kept in memory, and there is a limit to the size of a header, a line, a tag,
a value and the metadata, to the depth of nesting and to the number of channels,
elements and references. What the check of a DAMF set holds in memory at one
time has a limit of its own, 32 MiB: events in the order of their `samplePos`
need next to none of it, and a file with some hundred thousand events out of
order can pass it. To sort the events never makes it need more. Of an ADM file,
the references followed from its packs to their channels are at most 524,288,
those of all packs and objects together. A file past one of these limits exits
with 2 and says which; it is never checked in part. So does a file that can be
sound and has something this reader does not know: exit code 7 is for those that
are not. A synthetic ADM file of two hours with 25 columns and 112 MB of `axml`
took 6 MiB of memory.

The XML reader opens no file and no address and knows only the five entities of
XML: a document type declaration is refused. So are text in UTF-16 or UTF-32,
elements of the type Matrix, and WAVE audio other than PCM and floating point.
Of YAML it reads what DAMF writers use, mappings and lists of plain or quoted
values on one line each; anchors, tags, blocks of text, flow mappings and values
that go on in the next line are refused.

Each rule lists its first 20 findings, and counts them all.

## JSON

`--json` writes one document, described by
[`schemas/master-check.schema.json`](schemas/master-check.schema.json). `rules`
has the count of every rule with a finding, `findings` where each is: the file
or chunk (`part`), the line in it, the id and the sample. A master that is not
checked (exit 2) has the document of [a run that
fails](exit-codes.md#a-run-that-fails) instead.

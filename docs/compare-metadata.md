# Comparing object metadata

`oadec compare A --metadata B` says where, and by how much, the metadata of
the objects differs between A and B. Its use is the round trip: a master is
encoded, the stream is decoded, and the question is what became of the
positions, gains and sizes on the way.

```text
oadec compare film.atmos --metadata film.thd
oadec compare film.thd --metadata film.mkv --metadata-track 2
oadec compare film.atmos --metadata back.atmos --offset 1536 --map 10=11,11=10
oadec compare film.atmos --metadata back.atmos --json
```

Each side is a TrueHD Atmos or E-AC-3 JOC stream, a track of a Matroska or MP4
file (`--track` for A, `--metadata-track` for B), or the `.atmos` file of a DAMF
set. A set needs no audio. An ADM BWF file is refused (exit 2): no reader here
takes the values of one. So is a DAMF set in which a value could be read in two
ways or not at all: a line, an ID or a value that does not read, an ID that is
there twice, a bed channel without a name or with that of another, an object
whose first event gives no position, and two values of one compared field, or
of `rampLength`, for an element at one sample (`event.conflict`).
[`master-check`](master-check.md) lists what is wrong with such a set. Its other
errors leave no value in doubt, and the set is compared all the same: a bed
channel of an unknown name or out of its order, an object without an event, a
number of audio columns that is not that of the elements, and an event past the
end of the audio, which never happens. The two sides have to be on one sampling
frequency.

A set is also refused for a number no programme has, which `master-check` does
not look at: a rate over 192 000 Hz, a ramp of 2^32 samples or one that ends at
2^48 or later, a gain over +100 dB, and a coordinate or a size over 16 without
its sign.

The sound is not compared, and neither are snap, elevation, zones,
decorrelation, importance, dialog and music, trim bypass, screen and depth
factor, head tracking, warp mode and trims, nor the frame rate, the ids and the
order in the header. A stream is read as
`decode --format damf --metadata-only` writes it, of its first programme, and
the limits of that clock on a damaged stream are its limits too
([`exit-codes.md`](exit-codes.md)).

## What is compared

The value in force at every sample, and not the events. Two files that say the
same with other events are equal: an event that repeats a value, or a ramp in
two parts, is no difference. A ramp goes in a straight line from where the
element is when the event comes to where the event puts it, the gain as a
factor, as the renderer has it ([`render.md`](render.md)). An event
without `rampLength` has the one before it of its element. Between two events
every value is a line, so each such stretch is judged whole, and no sample is
left out. A bed channel is open at 0 dB until its first event.

An event starts the ramp in force again, whatever it gives. One that comes on
the way and gives `snap` alone, which is not compared, makes the element arrive
later, here as in the renderer.

| | differs above | |
|---|---|---|
| position | 0.001 | the largest of the three axes, each from -1 to 1 |
| gain | 0.05 dB | anything below -100 dB, silence among it, counts as -100 dB |
| size | 0.001 | from 0 to 1 |
| activity | -- | one of the two is active and the other is not |
| metadata | -- | one of the two has had no event yet |

For each element there is the largest difference with its place and both
values, the mean over the time compared, and the share of that time in which it
differs. Three findings are of the file and not of an element: objects without
a partner, bed channels that one side alone has, and a different length.

A set without its audio has no length. It is compared up to the end of the
other side, and where neither has one, up to the end of the last ramp of both.
One with an event at or after the end of the other side is longer than it, which
counts as a different length; what it does there is not compared. With
`--offset` the time that both sides have is compared, and not the start of the
one and the end of the other that it leaves over; `compared` in the JSON says
which samples of A those are.

The first line is the verdict and the elements follow, the one that differs for
the longest time first; ten are listed, and `--json` has all
([schema](schemas/compare-metadata.schema.json)). The exit code is that of
`compare`: 0 where nothing differs and no side has a fault, 7 where something
differs or a stream has a fault, 2 where there was no comparison.

## Which object is held against which

The first object of A against the first of B, and so on. Bed channels go by
their names. `--map 10=12` holds object 10 of A against object 12 of B, and
`--map 11=none` leaves object 11 out; the objects not named go by their order
among those left.

Every object of A is also held against every object of B at up to 8192
instants, or at fewer with more than 128 objects on each side. With more than
1448 on each no other mapping is looked for, and the run says so. Where another
one fits much better, the run says it as the `--map` to give. It never applies
one by itself, because two objects that were exchanged are a difference.

## A constant shift

An encoder can deliver the metadata some samples late. The run looks for one
shift, up to five seconds to either side, that brings the changes of A onto
those of B: the places where an element arrives and stays for at least 2048
samples. A place is reached when the ramp to it ends. The run says the shift
and what it would leave, and does not apply it:
`--offset 1536` holds sample T of A against sample T + 1536 of B.

There is not always an answer, and then the run says so and why:

- **the metadata comes to rest too seldom**: on one side fewer than eight
  arrivals stay. So it is where little changes, and in a scene that is always on
  the move;
- **the metadata repeats**: a scene that does the same every so often fits
  under several shifts alike. None of them is said. The JSON has the one that
  brings the most changes together, as a candidate to try with `--offset` and
  no measurement: it was not tried;
- **no one shift fits**: under half of the changes match, which is also what
  metadata that was thinned out or rounded in time looks like; or the shift
  that brings them together leaves more than half of the mean difference there
  is without it.

The last is a limit of the answer too: a shift that is real is not said where
other differences are as large. The mean is over all elements and the whole
time, so rounded positions beside few movements, or an object that stands still
at another size, can be enough. `--offset` with the candidate then shows whether
the largest differences go.

The two means are taken over the same samples: of A, of B, and of both. A shift
leaves out the start of one side and the end of the other, and what differs
there alone does not speak for it. The shift is held to none at all and not to
the `--offset` of the run, so the answer is the same with every `--offset` that
is within five seconds of it.

A path that sets off on time and settles late, as an encoder that smooths motion
leaves it, has late arrivals and is not shifted: an offset can then make the
difference larger. The run tries a shift before it says it, and calls it none
where the difference stays.

## Memory and temporary files

What is held in memory does not grow with the length. Events are sorted
through a window of 524 288; a set whose events are further out of the order of
time is refused. A stream's metadata and the sorted events, 60 bytes each, are
in a folder of the run under the system's temporary directory, which goes with
the run. A run that is killed leaves it.

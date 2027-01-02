# Exit codes

```text
0   the input decoded and nothing was found wrong with it
2   usage error, I/O error, unsupported input, or a decode that could not continue
4   the object output was written but does not carry the whole programme (a declared loss)
7   an integrity fault was detected that affects what was delivered
141 decode -o -: the receiver closed standard output before the samples ended
```

Every command uses the same codes, and 4 belongs to the object outputs alone
(below); the render of the object programme (`decode --render`) writes no
object file and has no declared loss to exit 4 on. Nor is a sample that
`--sample-format` clips to integers one: the run says how many and what gain
avoids them ([`output.md`](output.md)), and exits as it would have. Every command that delivers audio or metadata decides between 0 and 7
with the same list of faults that `verify` uses; `emdf` and `oamd`, which walk
only the metadata they report, run the checks of `verify` over the stream
beside their walk and take its verdict with their own, and every TrueHD
delivery with audio does the same beside its decode, which reads only the
substreams its presentation needs. That was not true before: `verify` read every counter and
exited 7, while `decode` re-derived a narrower rule of its own and exited 0
while printing the very CRC failure it had just found, and the object path
read no integrity flag at all.

TrueHD DAMF with `--metadata-only` checks the parity and CRC of every
segment that carries a trailer, including substreams outside the selected
presentation. It exits 7 for those failures, for concealed units and for an
invalid seamless branch.
Concealed units count at their full length in the metadata clock. Segments
without a trailer have no segment checksum to test. A malformed audio header
with a valid segment checksum, a missing unit or a repeated unit can escape
these checks: the command can then exit 0, and event times can shift. Run `oadec verify` for stream
integrity checking, or `oadec verify --decode` to also check decoded audio.

## What counts as a fault

Anything that makes the delivered output untrustworthy:

- a frame that would not decode;
- a failed frame CRC, access-unit parity, substream CRC, restart-header CRC or
  lossless check word;
- a sync error, a resynchronisation, or a byte of the file that was skipped or
  left trailing;
- an Object Audio Metadata or JOC payload that would not parse or whose
  declared size was wrong, or a JOC payload whose `joc_ext_config_idx` is
  reserved (the matrices of the previous frame are held in its place, as they
  are for a JOC payload of the wrong size);
- an E-AC-3 frame of an object programme that lost its JOC payload, and an EMDF
  container beside another that does not open
  ([`joc.md`](joc.md#where-the-objects-end));
- in an object output, objects of an E-AC-3 stream that end or become others:
  the output ends there and is partial. A render goes on where they end, with
  the channels, and that is no fault of the render;
- an Object Audio Metadata payload that parses and that an object output can
  make nothing of: one without an object element, or one that describes
  other beds or another number of objects than the first payload of the
  stream did (of a TrueHD stream, the first since the major sync that
  declared the programme: a sound major sync that declares another one
  starts the comparison again). The first is the first that can say what the
  programme is ([`oamd.md`](oamd.md)): a broken one before it of another number
  of elements than the audio has channels is one such error, and the sound ones
  after it are none;
  A payload that codes the reserved `object_size_idx` 3, or whose extended
  object element comes before its object element, is not one of these: it
  was refused (exit 7) up to 0.9.1 and is read since, the size marked and
  the element kept as its bytes, both counted in the loss ledger, and
  `verify` warns of the reserved size (`docs/oamd.md`);
- in a substream that carries EMDF, an E-AC-3 frame whose skip fields hold no
  container that opens, whether it is erased, broken, or declares a length its
  syntax disagrees with;
- an EMDF container or an Evolution frame whose data ends inside its
  protection block, every payload before it whole: `verify` names it
  `emdf.protection_truncated` or `evo.protection_truncated` rather than a
  container that does not open, and its payloads are not used, as those of a
  container that does not open are not;
- a TrueHD extra-data block whose header parity, padding, parity byte or
  length is wrong, or whose Evolution container will not open;
- a sample the decoder produced beyond 24 bits, which the writer can only
  clamp;
- a configuration that changed at a major sync after the output began, or
  the channels of the presentation under it, their count at a restart header
  or their assignment at a major sync (round 8): the output ends at that
  access unit, its files are finished, and the run says where it stopped; a
  decode that splits at a change writes a part of its own from there
  instead;
- a TrueHD access unit concealed with silence, or a gap filled with the
  silence it took, or a gap whose length could not be told and was left as it
  was (see [`truehd.md`](truehd.md), *Damaged access units*);
- a dependent substream that was seen and whose channels did not reach the
  output, an unreadable custom channel map, a dependent substream misaligned
  with its independent one, or a channel layout that changed mid-stream;
- silence for damaged E-AC-3 frames that a decode left out, being more than
  4.002 seconds and 16 samples for each of their bytes, and once a frame group
  ([`eac3.md`](eac3.md#a-frame-with-a-failed-crc)); `verify` counts every frame,
  and has the damage itself to say;
- a substream frame repeated inside one frame group, or a substream that
  stopped supplying frames and was flushed so that the groups after it could
  be delivered, leaving a group without its frame. To the object outputs and
  `--render` one that stops with all its frames given is none where a part
  ends: where JOC objects end, begin or are others, since a programme of other
  substreams can follow there (from round 20). Between two groups of one part
  it is one, whatever the substream carried.

Several things are deliberately **not** faults. A second programme in the bit
stream is legal (clause E.2.8.3) and skipping it is what a decoder should do,
so it is printed and not counted. A frame that ends inside its own tail is out
of spec but decodes to audio that FFmpeg, Dolby and oadec all agree on, so it
is counted and reported without changing the verdict of a decode; `verify`
still calls the file non-conformant, because that is what `verify` is for.
And an EMDF payload configuration outside TS 103 420 Table 56, or a
`complexity_index_type_a` that disagrees with the object total of the Object
Audio Metadata, changes neither the audio nor the metadata a decode delivers:
`verify` counts both and exits 7, and a decode of the same file keeps its
verdict. So it is with JOC payloads that no frame declares, and in a decode to
samples or a render with the place where the JOC objects end or begin: `verify`
exits 7 for them.

A protection word that is not checked is no fault either. How the words of a
container are computed is not public (ETSI TS 102 366 clause H.2.2.4.3) and
oadec has no key, so no word is ever checked: every JSON report that counts
what the containers declare of their protection says
`"verification": "not_attempted"`, in every stream, and nothing fails on it.

Each of these is a rule with a name, and the catalog says of every rule of
the AC-3 family which side of that line it is on: `oadec rules <name>` prints
`Delivery:`, `verify --json` carries `delivery` beside every rule that fired,
and [`conformance-rules.md`](conformance-rules.md) has a column for it.

The list is one list. `verify` once read it and `decode` re-derived a
narrower one; then the object outputs counted a payload they could not use
that `verify` never looked at, and exited 7 on a stream `verify` called clean
while saying that `verify` reports the same faults. What keeps it one list is
not care: `crates/oadec-fuzz` changes the streams of the repository at random,
puts each to every command, and holds their answers to the sentences of this
page ([`testing-tools.md`](testing-tools.md)).

A Matroska or MP4 file that is cut or damaged is a fault of every command that
reads a track of it, whatever the track itself says; before the first byte of
the track it is an error (exit 2).
[`matroska.md`](matroska.md#a-file-that-is-cut-or-damaged) and
[`mp4.md`](mp4.md#a-file-that-is-cut-or-damaged) have the cases, and what is a
warning instead.

## What a fault does

The output is still written, and one of full length takes the name asked for.
Output that lacks a part of the programme is kept beside that name, as
`film.partial.wav` or the DAMF set `film.partial`, and leaves what was there alone; the exit code is
the one the run has either way
([`output.md`](output.md#when-output-files-open)). A TrueHD access unit that does
not decode is written too, as silence in its place, so the programme keeps its
length; `decode --on-error stop` ends the decode there instead (exit 2), as it
did before. With `--fill-missing`, silence that stands in for access units or
frame groups that are not in the stream is such a finding too (exit 7)
([`truehd.md`](truehd.md#filling-what-is-missing)), and so are samples of a
TrueHD stream that were muted because they were a burst after missing access
units (`--on-burst mute`, the default; [`truehd.md`](truehd.md#after-a-loss)).
An independent AC-3 or E-AC-3 frame that does not decode is
replaced with overlapping silence. A complete E-AC-3 syncframe that fails its CRC
is concealed by default, and so is one whose header does not read, where the
stream proves that it is one
([`eac3.md`](eac3.md#a-syncframe-whose-header-does-not-read)).
`--on-crc-error decode` selects the old audio and
metadata behaviour. AC-3 output is identical under either policy. Both
policies report the failed CRC. A concealed carrier does not also count as a missing
EMDF container. An object decode that never finds usable JOC and OAMD exits
with the usual missing-programme error (2).

```text
integrity: 1 CRC failures, 1 E-AC-3 syncframes concealed after CRC failure
first problem: frame 22: CRC failure
the output contains concealed syncframes; `oadec verify` inspects the original frame bodies
```

The first problem is one of those the line above it counts. Where a render or
an object output has the whole sound of a part in other channels than those
the stream began with, that change is no problem and is not named as one; nor
is a dependent substream that ends where its part does.

A clean decode prints none of this. There is no flag to turn the verdict off:
if a permissive mode is ever wanted it should be asked for explicitly, and
until then a script that wants the audio regardless can ignore the status.

## The state of a delivery

An exit code says whether something was found wrong; what the output can be
used as is a second question, and a program that reads the JSON of a decode
has one field for it. `decode --json`, `--report` and the `finish` record of
`--events` carry the same `delivery`:

```json
{"status": "partial", "reason": "input_cut",
 "files": [{"asked": "film.wav", "path": "film.partial.wav", "partial": "input_cut"}],
 "length": {"samples": 1234560, "seconds": 25.72, "exact": false,
            "missing_count": 0, "missing": []}}
```

| `status` | the output | goes with exit |
|---|---|---|
| `complete` | goes to the end of the programme, and nothing was found wrong with it | 0, 4, and 2 where something after the output failed |
| `damaged` | goes to the end of the programme; a part of it is concealed, damaged or missing | 7, and 0 where a missing part is all there is |
| `partial` | is a part of what was asked for, or does not have the name asked for | 7, 2, 141, and 0 or 4 where only the end of the stream is cut |
| `failed` | there is none | 2 as a rule |

A declared loss (exit 4) leaves a delivery `complete`: its `verdict` is
`lossy`. The exit code is decided as it was before this field, and does not
follow from it.

- `reason` says why an output is partial, and is null for the other states:
  `input_cut` (the input ends inside its last unit), `layout_change` (the
  channels or the sampling frequency changed, or the JOC objects ended or
  became others, and the output ends there),
  `decode_stopped` (the decode could not go on), `name_held` (the output is
  whole, but the file at its name could not be replaced), `receiver_closed`
  (the receiver closed standard output) and, of a run with several members,
  `member_failed` (one of them has no output).
- `files` has every file of the output with the name asked for and the name it
  has; `partial` is the reason where the two differ. Standard output is `-`.
  It and a device have one name, so theirs is null, and `reason` alone says
  that what they were given is partial.
  Reports, logs and the other files beside an output are not in it.
- `length.exact` says that the output is as long as the programme, or as the
  part of it that was asked for: from the unit `--start` begins at, and with
  the repeated access units that `--keep-duplicates` keeps. **It is false
  wherever that is in doubt**: for a partial output, an invalid seamless
  branch, bytes that are no access unit or frame at the start or the end of the
  stream or between units, a frame that was dropped, silence for damaged frames
  that was left out, a gap or a missing part that was left unfilled, a TrueHD gap that was filled (the timing of the
  stream gives its length only modulo 65,536 samples), a failed lossless check
  (it can come of a unit that is not there) and a concealed TrueHD access unit
  at the end (it can be shorter than the silence for it). Units concealed before
  the end keep it true, except in an output without audio, and so do AC-3 and
  E-AC-3 frames concealed after a failed CRC and damaged metadata.
- `length.missing` lists the first 256 parts of the programme that the stream
  does not hold, and `missing_count` counts them all. `byte_offset` is the
  first byte of the unit after the part, `sample` the first sample after it in
  the output (null where no output says it), `samples` its length, **null
  where the stream does not settle it**, `filled` whether silence of that
  length stands in its place, and `basis` what says that it is missing. Where
  `--fill-missing` was asked for and left the part as it is, `unfilled` says
  why. A missing part alone is `damaged`, and changes no exit code. The place
  is the one that shows the loss, in a TrueHD stream the next restart header:
  the sound right before it can be damaged too, and `suspect` says from where
  on.
- `suspect` is there where access units of a TrueHD stream are missing right
  before a unit without a restart header
  ([`truehd.md`](truehd.md#after-a-loss)): `count`, `muted_samples`, and in
  `places` the first 256 of them. `byte_offset` is the first byte of the unit
  after the missing ones, `sample` its first sample in the output, and
  `samples` the length that rests on the missing units: to the next restart
  header, the next such place or the end of the output, whichever comes first. `peak_dbfs` is the peak decoded there, and `muted` what was muted of
  it (`sample`, `samples`, `channels`), or null; the two are not there where no
  audio was decoded. `sound` is there, and true, where the lossless check of
  the restart header shows that nothing is missing after all. With a place
  that is not `sound` the length is not `exact`, and an output that would be
  `complete` is `damaged`.
  Muted samples exit 7; a place where nothing was muted changes no exit code.
- `length.flushed_tail_samples` is on the audio outputs that end in JOC
  objects: their last 1,217 samples are reconstructed with silence after the
  end of the stream ([`joc.md`](joc.md)), or all of them where it is shorter
  than that. A render that ends in channels alone
  does not have the field, and one whose objects begin again within those
  samples has the number from there on.
- `length.dropped_delay_samples` is there where `--drop-decoder-delay` left
  samples out, and is how many, per channel; `length.samples` does not count
  them. They are no missing part and change neither `status` nor `exact`. The
  `sample` of a missing part counts them: take them off for its place in the
  file. A decode that could not go on to its end does not have the field.

With `-p all` or `--programme all` each member has a `delivery` of its own,
and the run has one with the heaviest state among them (`failed`, `partial`,
`damaged`, `complete`), all their files and the length of the longest. A
member without an output makes the run `failed` only where no other has one:
beside others it is `partial`, `member_failed`, so that `failed` always means
that there are no files. The missing parts are with the members, one member or
several, and only their number is with the run. Under `--programme all`,
syncframes concealed for a failed CRC that belong to no reported programme
(`unassigned_crc_syncframes`) make the run at least `damaged` and its
`length.exact` false, even where every member is `complete`.

### A run that fails

A command given `--json` writes one document at every exit code once it has
started, and `decode --report -` does too. It goes to standard output. Where the samples do
(`decode -o - --json`) it is the last line of standard error instead, also when
the run fails ([`streaming.md`](streaming.md#what-goes-where)). Where the run
has no report, the document says why:

```json
{"stream": "film.ec3", "error": "...", "error_kind": "no_stream",
 "error_chain": ["..."], "verdict": "failed", "exit_code": 2,
 "delivery": {"status": "failed", "reason": null, "files": [], "length": {}}}
```

(`length` is shortened here.) `error_kind` is the kind of the `error` record of
`--events`, and only a decode has a `delivery`. An output that was finished
before the failure is in it: a report that cannot be written does not take
back the audio. A file named with `--report` is written by a run that has a
report, and is left as it was by one that has none. With `--format damf`,
`--format adm` and `--render`, an input that is gone by the time of the report
changes neither the report nor the exit code; one whose name is there and
cannot be looked at (its permissions, say) fails the report with exit 2, and the
error names both files. That is also so of a deleted input on a file system that
keeps the name until the last handle is closed (exFAT, a network share). The
hidden `--joc-tap` decodes the input again after the output is written: an input
that is gone by then is named, and the run exits 2 with the output in place.

**Exit 2 with nothing on standard output is a command line that was refused
before any work was done**, and the reason is on standard error alone. This
holds only where standard output was to carry the document, so not for
`-o - --json`. It is the case for arguments that do not parse (an unknown option, a missing value,
or `--json` with an option that prints text: `--dump` of `emdf` and `oamd`,
`--markdown` of `rules`), where no log is opened either, for `--json` together
with `--events -`, which both ask for standard output, and, while standard
output is redirected to a file, for files that are not apart or cannot be
opened, since that file may be one of them.

## What the object outputs cannot carry

`decode --format damf|adm` maps the programme into formats that cannot hold all
of it. Every such mapping is counted in a loss ledger where it happens and
printed once per run, one line per class:

- **profile reductions** -- the Dolby Atmos master ADM profile has no field:
  the interpolation length is fixed at 250 samples, an active object's
  importance, a bed event, a screen reference and a trim bypass are not
  written. Dolby's own converters drop them the same way. Printed, exit 0.
- **not representable in DAMF or the ADM profile** -- distance, divergence,
  additional table data, alternate object data, an
  element without a syntax or one kept as its bytes, the bed channel
  distribution, reserved data (a reserved `object_size_idx` or
  `object_div_mode` among it), and a reserved zone index read as all.
  Printed, exit 0.
- **trim configurations** -- DAMF writes the stream's trims by default
  (`--trim-mode stream`). ADM and DAMF with `--trim-mode none` drop them.
- **approximations** -- oadec's own choice where the formats leave room:
  a warp mode other than the one the output reads as (the outputs name
  the stream's unless `--warp-mode` names another or `none`; with none an
  encoder reads warping), differing size axes written with the
  width, a first event held from sample 0, an event superseded at the same
  sample, an event beyond the programme end. Printed, exit 0.
- **written with loss** -- something is missing or outside the profile at the
  user's request or because the input was anomalous: ISF elements dropped
  (`--isf drop`; the default refuses such a programme with exit 2), an
  out-of-order event written as delivered in DAMF, a programme that is not at
  48 kHz written as ADM (`--adm-allow-non-profile-rate`; the default refuses
  with exit 2). Printed, **exit 4**.

A programme the formats cannot hold at all is refused before anything is
written, exit 2: ISF objects without `--isf drop`, a reserved ISF code, a
programme whose beds, ISF and dynamic objects do not add up to the
presentation's channels, and a programme in which two bed instances carry the
same channel (a master file has one channel for it, so one instance would
overwrite the other). The last is tested at the DAMF and the ADM writer; that
the run ends with exit 2 was read from the code and not run, since no stream
with two bed instances could be made to run it (`docs/oamd.md`).

`--adm-interpolation real` is not a loss and does not change the code: it
writes the stream's own ramp lengths in full, which puts the file outside the
Dolby profile. The run says so on stderr, the `dbmd` tool string carries the
mark, and the file cannot take `--dolby-origin-tag`.

`--loss-report FILE` writes the same ledger as JSON. An integrity fault still
wins: a run that is both faulty and lossy prints both and exits 7. A run whose
only losses are profile reductions prints them and exits 0, because that is
what the format is.

## Which commands return which

| Command | 0 | 7 | 2 |
|---|---|---|---|
| `verify` | clean | non-conformant; with `--decode`, also a failed lossless check word or a presentation whose decode stopped | could not be read, or holds no stream |
| `info` | the stream was read | its Matroska or MP4 file is cut or damaged behind the first byte of the track | could not be read, or holds no stream |
| `emdf`, `oamd` | clean | non-conformant: a fault `verify` finds in the stream, or one in the metadata they read | could not be read, or holds no stream |
| `decode` (PCM, WAV, CAF, W64, DAMF, ADM, objects) | clean | a fault above, a TrueHD access unit or a frame of AC-3 or E-AC-3 concealed among them | fatal decode failure (a TrueHD one only with `--on-error stop`, or before the first output sample), no access unit or whole syncframe in the file, a configuration change before any output, a DVD-Audio (FBB) stream whose second channel group runs at another rate, an object output asked of an FBB stream or of a TrueHD stream whose first major sync declares no 16-channel presentation, a TrueHD stream whose first Object Audio Metadata places its elements in other columns than its major sync (an object output, `docs/oamd.md`), or an option that does not apply (below) |
| `decode --format damf\|adm` with a declared loss | -- | 4 (above) | -- |
| `decode --render` | as `decode`; what the programme model does not carry is in its loss lines and is no declared loss (`docs/render.md`) | as `decode`, and an E-AC-3 stream whose sampling frequency, or the layout or number of whose JOC objects, changes part way: the render ends at the change | as `decode`, and a sample of the render that is not a finite number, or a TrueHD stream whose first Object Audio Metadata places its elements in other columns than its major sync (`docs/render.md`) |
| `decode -o -` | as `decode` | as `decode`, and a change of the channels or the sampling frequency (below) | as `decode`, and an object format, `--format caf` or `w64`, `--split-mono`, a terminal on standard output, or `--report -` (below) |
| `master-check` | no error; there can be warnings ([`master-check.md`](master-check.md)) | the parts of the master contradict each other, or one is missing | could not be read, is no DAMF set or ADM BWF file, or has something the reader does not take |
| `compare` | matches and clean | differs, or a fault above | could not be read, holds no stream, or an option that does not apply (below) |
| `compare --metadata` | the object metadata is equal and both sides are clean | it differs, an object, a bed channel or the length among it, or a fault above on either side | a side could not be read, is an ADM BWF file, holds no object metadata or metadata the reader does not take, the sampling frequencies differ, or `--map` or `--offset` does not fit ([`compare-metadata.md`](compare-metadata.md)) |
| `thd-demux`, `repair`, `eac3-joc-config`, `eac3-joc-offset`, `eac3-ecpl-inject` | the stream was written; one that ends inside a unit as a partial file with a warning (`repair` copies the cut unit, and its file is whole) | — | could not be read or written, or holds nothing the command works on: no TrueHD access unit (for `thd-demux` also a file in which no major sync holds), no whole syncframe, no frame with coupling to inject into; the file that was there stays |

## A decode to standard output

`decode -o -` writes its samples to standard output as they are decoded
([`streaming.md`](streaming.md)), and its verdict is the verdict of the same
decode to a file. Three things are its own.

A change of the channels or the sampling frequency in the middle of the
stream ends the samples there and the run exits 7, because a receiver of
headerless samples cannot be told their width changed;
`--on-layout-change fixed` keeps the layout of the first unit where the codec
offers it, and the change is still a fault (exit 7). The samples do not end
at an E-AC-3 access unit that lacks a dependent beside damage, unless the
dropped dependent has kept its sync word ([`eac3.md`](eac3.md)): they go on, with silence in the channels it does not
carry. It is counted as a change of the layout (`program.layout_change`) all
the same, and `split`, below, begins a part at it. Where the channels of the
core itself are others, the samples end, damage or not.

An AC-3 family stream whose sampling frequency changes ends any output there,
to a file too and under `fixed`, exit 7 (`program.rate_change`,
[`eac3.md`](eac3.md)), and the file, a render too, or the set is then partial
([`output.md`](output.md)); `split` begins a part, and follows it as below. A damaged first frame that is
decoded all the same says the rate of the output, which then ends at the next
sound frame of another. An object output counts nothing behind the point it
ended at.

`--on-layout-change split` (a file output only; `-o -` refuses it, exit 2)
follows the change instead: the samples after it go on in the next part,
`NAME.002.wav` and on, each with its own header. A change the stream signals
and the decode followed is not a fault by itself, because nothing of what was
delivered is wrong: every sample is in a part shaped as it was coded. So it
leaves the verdict alone. For E-AC-3 the programme decoder counts it in
`layout_follows`, which no verdict reads, and a change of the sampling
frequency of an AC-3 family stream is not counted at all; for TrueHD the checks of `verify`
count it under `config.changed`, which the delivery leaves out of its
verdict when it followed the change, and every other rule still counts: a
join of two streams at one sampling rate that breaks the timing
(`timing.invalid_branch`) is a fault, exit 7, whether or not the change was
followed. At a new sampling rate the timing starts again, so no branch is
judged there; a unit that was late before it is a warning,
`timing.missed_output`. `verify` itself is not
told what a decode followed, and calls such a stream non-conformant as it
always did. An object output that splits (a set for each configuration of a
TrueHD stream, round 11, and for each part of an E-AC-3 programme that has
objects, round 20) is judged the same way: objects that end, begin or become
others are followed, exit 0, where the one output without the option ends at
the first of them or has silence ahead of its objects, exit 7. The parts of
channels alone are in no set, which is said and is no fault either.

A valid TrueHD branch with an output timing jump at the same peak data rate
raises `timing.same_rate_jump`. `timing.missed_output` reports a late unit
whose restart interval did not fail the timing check. These warnings give
exit 7 under `verify --fail-on warning`. Default `verify` and decode report
the warnings and keep their verdict. `decode --metadata-only` of a TrueHD
stream exits 7 for an invalid branch as the other outputs do, and does not
report the warnings; run `oadec verify` for them.

`decode -p all` writes every presentation to a file of its own, and
`decode --programme all` every programme; each run exits with the code of
[every member](#every-programme-and-every-presentation) below. A programme
that `--programme` names and the stream does not carry is exit 2, and no
file is left.
So is a stream that carries other programmes but not programme 0, the one
`decode`, `info` and `verify` take where none is named: the error
names the ones it does carry. Up to 0.21.0 `info` and `verify` printed nothing
about such a stream and exited 0.

What cannot go to standard output is refused before the stream is read, exit
2: `--format damf`, `adm`, `caf` or `w64`, whose files are gone back over when
they are closed; `--split-mono`, which writes a file of each channel; standard
output on a terminal; and `--report -`, which would put JSON beside the
samples.

A receiver that closes the pipe before the samples end, as `head -c` does,
ends the run with one line on standard error and exit **141**, the status a
shell gives a process that `SIGPIPE` ended. What the receiver read is a
correct beginning of the samples; the decode is not judged, since it did not
end. Only the samples on standard output end a run this way: a report that
cannot be written to a closed pipe is still an I/O error, exit 2.

## Every programme and every presentation

`decode --programme all` decodes every programme of an AC-3 or E-AC-3 stream,
and `decode -p all` every presentation of a TrueHD stream, each to a file of
its own. Each member, programme or presentation, has the exit code the
decode of it alone (`--programme N`, `-p N`) ends with on the same stream:
0 or 7 by its verdict, and 2 where its decode could not go on, such as a
file of its own that cannot be written. A member that fails is that member's:
the others are decoded on, to the end of the stream. The exception is `-p all`
without `--json` or `--report`: a file that cannot be written there takes back
the files of every presentation
([`output.md`](output.md#when-writing-fails)).

The run ends with the code whose meaning weighs most among its members, and
not with the largest number:

```text
2   if any member's decode could not go on
7   otherwise, if any member is faulty, or a concealed syncframe belongs to none
4   otherwise, if any member was written with a declared loss
0   otherwise: every member is clean
```

The order has a place for 4, but no such run ends with it today: both commands
write samples only, and a declared loss is of the object outputs. The
syncframes that belong to no member are counted in
`unassigned_crc_syncframes` ([`streaming.md`](streaming.md)).

141 never ends such a run: neither writes to standard output (`-o -` is
refused, exit 2). An error of the run itself, before any member, is exit 2
as for a decode of one: a stream that cannot be read or holds no stream, an
option that does not apply, a TrueHD stream given `--programme all` or an
AC-3 family stream given `-p all`.

With `--json` or `--report`, the report keeps each member's own verdict
beside the run's: `programmes` (or `presentations`) holds an entry for every
member, by id in ascending order, with its `verdict` and `exit_code`, and
`combined_exit_code` is the code the run ended with. A member that failed
has the verdict `failed`, exit code 2, and its `error`.

## An option that does not apply

An option with nothing to act on is refused, exit 2, in a sentence that says
where it applies, and nothing is written. It used to be taken and to change
nothing: `decode --no-dither` on a TrueHD stream wrote the bytes it writes
without the option, `decode --loss-report` with a WAVE output wrote no
report, `decode --fps 25` with an ADM file put the rate in no file, and
`compare -p 0` on an E-AC-3 stream compared its one programme. A run that
reads as having applied an option is taken for the run of that option, and
for a measurement that is a wrong number under a right name.

Four options are the exception, so that one command line serves a batch.
`--joc-compat` and `--aht-coupling-fill` are taken by a decode they have nothing
to act on in, but not with `--metadata-only`. The run says that `dolby` or
`dolby-unmuted` changes nothing there; of `standard` and `none` it says nothing.
A render of E-AC-3 JOC takes `--render-timing` and says nothing of it. A decode
of AC-3 or E-AC-3 takes `--threads` and says that it changes nothing; `-p all`
and `--metadata-only` refuse it.

`decode --metadata-only` takes fewer options than the table says of an object
output; [`output.md`](output.md#damf-metadata-only) has its list.

| Option | Applies to | Refused on |
|---|---|---|
| `--core-only`, `--no-dither`, `--no-tpnp`, `--ecpl-spec` (`decode`, `compare`) | an AC-3 or E-AC-3 stream | a TrueHD stream; `--core-only` also with an object output and `--render` |
| `--drop-decoder-delay` (`decode`) | a decode of an AC-3 or E-AC-3 stream to samples (`--format pcm`, `wav`, `caf` or `w64`) | a TrueHD stream, an object output and `--render` |
| `--no-clip-gain`, `--flat-quadrature`, `--sparse-as-printed`, `--steep-as-printed`, and the hidden `--joc-lag`, `--joc-low-band`, `--joc-low-fir`, `--joc-phase` | the object decode of an E-AC-3 stream: `--format damf` or `adm`, and `--render` | a TrueHD stream, and the channel decode of an E-AC-3 one |
| `--joc-tap` (hidden) | the object decode of an E-AC-3 stream to `--format damf` or `adm` | a TrueHD stream, a sample output, `--render`, `--metadata-only` and `--on-layout-change split` |
| `--joc-tap-leading-channels` (hidden) | `--joc-tap`; it changes only the dump of a stream that begins with channels alone | a decode without `--joc-tap` |
| `--joc-compat` (`decode`) | the object decode of an E-AC-3 stream, `--render` too; elsewhere it changes nothing (above) | `--metadata-only`, of either codec |
| `--aht-coupling-fill` (`decode`) | an AC-3 or E-AC-3 stream decoded with dither; elsewhere it changes nothing (above) | `--metadata-only`, of either codec |
| `-p`, `--presentation` (`decode` to samples, `compare`) | a TrueHD stream | an AC-3 or E-AC-3 stream, which has programmes (`--programme`) and no presentations (`--core-only` writes the channels of an independent substream alone) |
| `--keep-duplicates` (`decode`, `compare`) | a TrueHD stream | an AC-3 or E-AC-3 stream |
| `--on-error` | a TrueHD stream | an AC-3 or E-AC-3 stream, and `--metadata-only` |
| `--on-burst` (`decode`) | a TrueHD stream | an AC-3 or E-AC-3 stream, and `--metadata-only` |
| `--fill-missing` (`decode`) | every stream and output; an AC-3 or E-AC-3 stream without JOC has nothing it could fill | `--on-error stop`, `--start`, `--metadata-only` and `--joc-tap` |
| `--expected-seconds` (`verify`) | an AC-3 or E-AC-3 stream | a TrueHD stream; a length that is not from 0 to 1000000000 |
| `--on-crc-error` | decode of an AC-3 or E-AC-3 stream, including object outputs and renders. AC-3 retains its checksum handling | a TrueHD stream, and `-p all` |
| `--threads` (`decode`) | the decode of one presentation of a TrueHD stream, to samples or objects, and `--render`; on an AC-3 or E-AC-3 stream it changes nothing, and stderr says so | `-p all` and `--metadata-only` |
| `--start` | the sample outputs of a TrueHD stream | an AC-3 or E-AC-3 stream, an object output and `--render` |
| `--order` (`decode`) | a sample output | an object output, which has the order of its format, and `--render` |
| `--no-bed-conform`, `--all-events`, `--loss-report`, `--isf` | an object output (`--format damf` or `adm`) | a sample output and `--render`; `--metadata-only` refuses `--loss-report` |
| `--metadata-only` | `--format damf` with a named output | every other output, `-o -` and `--render` |
| `--render-timing` | `--render` (a TrueHD stream; E-AC-3 JOC has one timing under either value) | a decode without `--render` |
| `--hrir`, `--binaural-lfe` | `--render binaural` | every other output |
| `--warp-mode` | `--format damf` or `adm`, and `--render 2.0`, `5.1`, `5.1.2` or `5.1.4` | channel sample outputs and other render layouts; `--render` refuses the value `none` |
| `--trim-mode` | `--format damf` | `--format adm`, sample outputs and `--render` |
| `--dolby-origin-tag`, `--adm-allow-non-profile-rate`, `--adm-interpolation` | `--format adm` | `--format damf`, a sample output and `--render` |
| `--fps` | `--format damf` | `--format adm`, a sample output and `--render` |
| `--json`, `--report` (`decode`) | every output | `--report -` with `-o -`; `--json` or `--report -` with `--events -`; a `--report` that names a file the run reads or writes, or one inside the `--joc-tap` directory |
| `--events` (`decode`, `verify`) | every output | `--events -` with `--json`, `-o -` or `--report -`; a file the run also reads or writes, or one inside the `--joc-tap` directory. A log that cannot be written makes a successful run exit 2 |
| `--on-layout-change stop`, `fixed` (`decode`) | a sample output (`--format pcm`, `wav`, `caf` or `w64`) | an object output and `--render` |
| `--on-layout-change fixed` | an AC-3 or E-AC-3 stream | a TrueHD stream, whose decoder has no layout to keep |
| `--on-layout-change split` | a sample output to a file, with `--split-mono` too, and an object output | `-o -`, `--render`, and the hidden `--joc-tap` |
| `--sample-format`, `--split-mono` (`decode`) | a sample output (`--format pcm`, `wav`, `caf` or `w64`), and `--render` | an object output |
| `--split-mono` | a sample output to a file, with `--on-layout-change split` too | `-o -` |
| `--bext` (`decode`) | a WAVE file (`--format wav`, the default), of `--render` too | `--format pcm`, `caf` or `w64`, an object output, and `-o -` |
| `--programme N` | an AC-3 or E-AC-3 stream, in `decode`, `compare`, `info` and `verify` | a TrueHD stream, an object output, `--render`, and `-p all` |
| `--decorrelate` (`decode`, experimental) | a decode of an AC-3 or E-AC-3 stream to samples (`--format pcm`, `wav`, `caf` or `w64`) | a TrueHD stream, an object output, `--render`, and `-p all` |
| `-p all` (`decode`) | a TrueHD stream to sample files, with `--json` and `--report` | an object output, `--render`, `-o -`, `--on-layout-change`, `--start`, `--on-error stop`, `--threads`, `--programme`, the options of an AC-3 family decode (`--core-only`, `--no-dither`, `--no-tpnp`, `--ecpl-spec`, `--decorrelate`, `--drop-decoder-delay`, `--on-crc-error`), `--pipeline-stats` without a report, and an AC-3 or E-AC-3 stream |
| `--programme all` (`decode`) | an AC-3 or E-AC-3 stream to sample files, from a file or a pipe, with `--json` and `--report` | an object output, `--render`, `-o -`, `--on-layout-change`, `--start`, `-p`, the options of a TrueHD decode (`--on-error`, `--on-burst`, `--keep-duplicates`), and a TrueHD stream |
| `--reference-format` (`compare`) | a TrueHD stream | an AC-3 or E-AC-3 stream, whose reference is 32-bit float |
| `--worst` (`compare`) | an AC-3 or E-AC-3 stream | a TrueHD stream, whose comparison is exact and lists its mismatches (`--report`) |
| `--require-disc bd` (`verify`) | either family | -- |
| `--require-profile` (`verify`) | an AC-3 or E-AC-3 stream | a TrueHD stream |
| `--require-disc hddvd`, `dvda`, `--trace-fifo`, `--census` (`verify`) | a TrueHD stream | an AC-3 or E-AC-3 stream |

With an object output a presentation names the object programme of either
family, and is held to that as it was. An option given at its default is
refused as one given away from it (`--fps 24` with an ADM file, `--isf error`
with a WAVE output, `--order interchange` with a DAMF set): what is refused
is that it was given. A call of `oadec_engine::api` can tell an option only by
its value, so it refuses the ones that are away from their default, in the
same words. `verify --decode` is taken on a stream of the AC-3 family.
`verify` reads every frame of such a stream to its last bit and makes no
samples of it, and with `--decode` it makes them: what it asks for is done.
Nothing in a stream of that family checks its samples, so the verdict, the
findings and the fields of the JSON report are the same with it and without.
The text can have two rows more, which are of the samples: `JOC core level:`
where the stream carries more than one clip gain, and `Concealed:` where a
frame would not decode.

## The threshold of `verify`

Every check is a named rule with a default severity (`info`, `warning`,
`error` or `fatal`; `oadec rules` lists them and
[`conformance-rules.md`](conformance-rules.md) has the sources), on a TrueHD
stream and on a stream of the AC-3 family. `verify` exits 7 when its worst
finding is at or above `--fail-on`, `error` by default. Every fault in the
list above is a rule at `error` or `fatal`, so the default is the verdict
`verify` has always given, and the counters of `verify --json` are unchanged.
`--fail-on warning` also fails on rules no public specification or
measurement confirms, and on a stream of the AC-3 family on an element of an
Object Audio Metadata payload that declares a stale size, which is counted and
judges nothing by default. `--fail-on info` fails on anything that was found
at all, and on a stream of the AC-3 family that includes what only says where
the stream comes from: a JOC sequence counter that starts again or does not
follow the one before it, and a metadata container that declares another
syntax version, the reserved length of its primary word, or another key or
word length than the container before it
([`eac3.md`](eac3.md#what-a-metadata-container-declares-and-the-joc-sequence-counter)).
The Evolution syntax version and changes of protection identifier or word
length are `info` findings in TrueHD. A reserved primary protection length
in an Evolution container (`evo.protection_reserved`) is a `warning`.
A bit of a major sync or restart header that the description reserves
([`truehd.md`](truehd.md#the-bits-the-description-reserves)), and a delay
through the decoder buffer that changes in a stream whose major sync says it
is constant ([`truehd.md`](truehd.md#decoder-buffer)), are also reported.
`--fail-on fatal` passes a stream whose only faults
left it readable, which for the AC-3 family is every stream that has a frame,
since none of its rules is fatal. `--max-per-rule` changes what is listed and
never a count or a verdict. `--require-disc` adds a finding under
`disc.required`, an error, for each disc format it names that the stream does
not fit, so such a stream exits 7 at the default `--fail-on` and at `warning`
or `info`, and exits 0 under `--fail-on fatal`, which passes every finding at
`error`; without it the fit is reported and judges nothing. Of an AC-3 or E-AC-3 stream it takes `bd` alone, the bounds Figure
3-4 of the BDA white paper puts on a primary audio stream, and files what
breaks them under `disc.bd_primary`, an error; nothing is said of the fit
unless it is asked ([`eac3.md`](eac3.md#what-a-frame-breaks-of-the-constraints-on-an-encoder)).
`--require-profile` does the same for the deliveries of such a stream other
than a disc's primary audio: `bd-secondary` (`disc.bd_secondary`), `atsc`
(`profile.atsc`) and `cmaf` (`profile.cmaf`), each an error filed once where
the stream does not fit, so it exits 7 at the default `--fail-on` and exits 0
under `--fail-on fatal`, as with `--require-disc`; a TrueHD stream refuses the option
([`eac3.md`](eac3.md#delivery-profiles)).
`--trace-fifo` is about a TrueHD stream and is refused on any other. The
other commands keep the default: a decode is given no threshold.

`compare` folds the two questions together on purpose: a comparison against a
reference is only worth reporting if the decode under it was sound, and the
printed result says which of the two failed. A reference that holds bytes
after its last whole sample of every channel differs (exit 7), and the run says
how many and from which byte; so does a comparison of an AC-3 or E-AC-3 stream
in which a sample of either side is not a finite number, with how many and
where the first is, whatever the other side holds there. Up to 0.21.0 both were
a match, and so was an empty reference to a programme without a sample. A
stream of that family whose sampling frequency changes matches no reference
(exit 7), though every sample may agree: the run says where it changes first. A
`--reference-skip` past the end of the reference is an error (exit 2) for either
family. The reference has no header that `compare` reads: its channels and
sampling frequency are not checked, only its samples and its length. Under
`--core-only` the decode judged is that of the core, as with `decode --core-only`:
a dependent substream that ends around an unchanged core is no fault there, a
change of the core's own channels is, and `verify`, which reads the programme,
may answer otherwise ([`eac3.md`](eac3.md)).

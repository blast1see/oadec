# Changelog

All notable changes to `oadec` are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
Semantic Versioning.

## [Unreleased]

### Changed

- The example `object_render` plays the channels an E-AC-3 stream has before its
  first JOC objects, where it refused such a stream.
- A render from standard input of an E-AC-3 stream that has no frame to decode
  in its first 64 MiB, and then channels alone before its first JOC objects, is
  written with silence in place of those channels and exit code 7. It was
  refused with 2.
- The example `extract` of `oadec-mp4` is now `extract_mp4`: `oadec-mkv` has an
  example of the same name.

### Fixed

- `--render` keeps the objects of an E-AC-3 stream where metadata of another
  programme comes before them or behind a first payload without an update. They
  were silent to the end of the stream. DAMF and ADM output had lost the
  metadata of the whole stream in the second case.
- Where JOC objects begin again behind a part of channels alone, a render no
  longer plays the end of the objects before from places they had left.
- A render from standard input says so where channels alone behind 64 MiB of
  damage are silent.
- An object output or a render of a TrueHD file is judged by the file it began
  with. The checks beside the decode opened the input by its name at a time of
  their own: one deleted or replaced by then left whole sound with exit 2 and no
  report, or the verdict of another file. They now open it before the decode
  begins. Peak memory grows by about 8 MiB, whatever the length.
- On Windows, a report or an output named as a data stream of the input
  (`moved.thd:name`) is refused under every name the input has by then, a
  read-only input too. Where the input is a data stream itself
  (`carrier.bin:in`), its file and the other streams of it are refused: writing
  over the file took the input with it. A dot or a space before the colon is
  taken as part of the name, as Windows takes it.
- In a Matroska file of unknown size a `SeekHead` no longer leads to the tracks,
  or the timestamp scale, of the file behind it where a cluster came first. It
  leads only to a place where an element begins: not into another element, and
  not behind damage or an element longer than the file.
- A sync word that a read of the file or the pipe cuts in two no longer costs the
  E-AC-3 frame behind it, where more than 4 MiB without a frame come before it.
- A dependent E-AC-3 frame that fails its checksum and is of no known substream
  is told of its group, so that a receiver of objects hears of it.
- With `--on-layout-change split`, the last frame groups before a dependent
  substream leaves go over to its channels as they do without a split.
- `decode` counts the changes of the channel layout in the E-AC-3 groups it
  leaves out, as `verify` does.
- The timestamps report tells a stray timestamp from a gap by the one behind it,
  and a clock that is off by more than a step a block as drift and not as many
  gaps: over eight steps or more, each shorter than a unit of the sound, that
  lie on one line. A gap before the first unit of the sound is not taken for
  drift where such a clock comes behind it.
- TrueHD: what is missing between the first timestamp and the first unit that
  begins with a block is reported as a gap. So are gaps and overlaps behind
  blocks inside an access unit whose declared length is wrong, where up to 1 024
  such blocks come before the next unit that begins with one.
- A list of very many missing parts is told in constant time.
- `object_stream`: before the objects of an E-AC-3 stream begin, a JOC or OAMD
  payload that is broken is told as `Damaged`, also where the stream is then
  refused, and counted in `errors` where it is not. So are damage of a substream
  that is not the metadata carrier, a dependent frame that does not decode, a
  metadata carrier that is concealed though its checksum holds and, behind
  channels alone, a JOC payload that is declared and missing. Only the broken
  payloads and the missing ones were told, and only with `leading_channels`.
- `object_stream`: groups of channels alone that are delivered as silence,
  behind damage before the first objects, are told once as `Damaged`, with their
  number, where the objects come in.
- `object_stream`: a first payload of another programme no longer makes the
  reader call the sound ones behind it `Damaged`.
- The example `object_render` no longer falls silent where an E-AC-3 stream has
  metadata with an object more or less before its own first update.
- The hidden `--joc-tap` names the input when it is gone before its pass.

## [0.24.0] - 2027-01-01

### Breaking

- `oadec_spatial::ProgramError` has a variant more, `BrokenFirst`: a `match`
  that names them all needs an arm for it.
- `oadec_engine::spool::Spool::push` returns `io::Result<u64>`, the place of the
  record, where it returned `io::Result<()>`.
- `oadec_eac3::ProgramStats` has the new fields `silence_left_out` and
  `first_error_beside_changes`, and `oadec_engine::eac3_objects::TapOptions` has
  `leading_channels`: code that builds one by its fields, or takes it apart
  without `..`, needs them.
- `oadec_engine::oamd::OamdSummary` has a private field: it can no longer be
  built by its fields, or taken apart without `..`, outside the crate.

### Added

- `object_stream` (experimental): `ObjectColumn::element_id`, the id the
  metadata and the renderer know a column by, and `ObjectConfig::timeline`, a
  `Timeline` set up for the clock and the columns of the programme. `Timeline`
  is exported from the module.
- `object_stream`: `ObjectStreamOptions::leading_channels` delivers the channels
  an E-AC-3 stream has before its first JOC objects, each in an
  `ObjectColumn::Channel` behind the columns of the programme. The finding
  `ObjectsBegin` tells where the objects come in, and
  `ObjectError::ObjectsTooFar` that none came in the first 64 MiB. Off by
  default: such a stream is refused with `NoObjects` as before.
- `object_stream`: `ObjectFinding::Gap` has `at_sample`, the place of the gap in
  the stream. `first_sample` stays the number of samples delivered when it was
  told.
- `oadec_spatial`: `program::names_programme`, `Timeline::set_columns` and
  `PayloadCheck::set_columns`.
- **`oadec compare A --metadata B`** says where, and by how much, the object
  metadata of two files differs: streams, Matroska or MP4 tracks, or DAMF sets.
  It holds the position, gain, size and activity in force at every sample
  against each other, ramps included, and gives each element's largest
  difference, its place, the mean and the share of time. It names a constant
  shift, where that at least halves the mean difference, or a better mapping of
  the objects, and applies neither; `--offset` and `--map` do. `--json` has a
  schema. A set with a number no programme has, or with two values of an
  element at one sample, is refused; a set without audio that goes on past the
  end of the other side differs in length. See `docs/compare-metadata.md`.
- `oadec_spatial::inspect::read_updates` and `updates` read the events of a DAMF
  set as typed updates (`Elements`, `Set`, `Update`, and the bounds `MAX_RATE`,
  `MAX_SAMPLE`, `MAX_GAIN_DB` and `MAX_PLACE`).
- `oadec_render::Renderer::use_player_steps` and `set_player_warp`: the steps of
  the `player` render below, for a program that renders by itself.
- **An MP4 file as input.** `decode`, `info`, `verify`, `emdf`, `oamd`,
  `compare` and the other commands that take a TrueHD, AC-3 or E-AC-3 track of a
  Matroska file take one of an MP4 file too, plain or fragmented, from a file or
  a pipe; `--track N` is its `track_ID`. What the file is, is told by its
  content. The edit list is reported and not applied to the sound, an encrypted
  track is refused, and what is wrong with the file is in every report once.
  `docs/mp4.md` says what is read and what is not. The reader is a crate of its
  own, `oadec-mp4`. In a JSON report the `default` and `uid` of such a track are
  null, and its `container` has the `format` `MP4` and fields of its own.
- The adaptive hybrid transform of E-AC-3 is held to a second reading of the
  standard, written without sight of the decoder: the pointers, gains, codes and
  coefficients of 25 305 real frames agree, but for the choices `docs/eac3.md`
  lists. The decoder is unchanged.
- A decode of a Matroska or MP4 file says where its sound lies: when it begins, and
  where the timestamps of the file leave a gap or an overlap or drift away from
  it. It is `timestamps` in the `container` of a report, and a line on standard
  error where there is something to say. Where the timestamps cannot be held
  against the sound, the report says why and gives no measurement. Neither the
  output nor the exit code changes. `oadec_mkv::TrackReader::read_stamped` tells
  of each block as it begins, and `ContainerTrack::timestamps` gives what was
  found.
- `TapOptions::leading_channels` (the hidden `--joc-tap-leading-channels`, and
  `--leading-channels` of `examples/joc_tap.rs`): the tap of the JOC objects
  takes a stream that begins with channels alone from its first frame, where it
  refuses one otherwise. `oadec_eac3::program::layout_change_message` is the
  text of a change of channels.
- `oadec_truehd::extract::Framer` finds the access units of a stream in bytes
  that are somebody else's, as an `Extractor` does in its own.
- `oadec_engine::output::OutputGuard::and` puts two guards together: an output is
  written over the file of neither.
- `AdmWriter::events_error` gives the first error of the event store before
  `finish` does, and `Spool::record` reads a record back from the place
  `Spool::push` gave.
- `oadec_eac3::SilenceAllowance` and `ProgramDecoder::with_silence_allowance`: a
  limit on the silence for damaged frames. A `ProgramDecoder` has none unless it
  is given one. What was left out before a group is in `silence_left_out`,
  `groups_left_out` and `departed_left_out` of its `ProgramFrame`, and
  `oadec_engine` has `StreamEnd::silence_left_out_samples`.
- `departure` and `departure_left_out` of `oadec_eac3::ProgramFrame` say of the
  first substream that ended with a group, or with the last one left out before
  it, what `ProgramStats::first_error` would.

### Changed

- **A decode of a damaged E-AC-3 stream writes no more silence than the stream
  has room for.** Frame groups with nothing but silence in the place of damaged
  frames have 4.002 seconds, once in a stream, and 16 samples for each byte of
  the damaged independent syncframes. A group past that is left out, but never
  the first. The end of a sound right before the damage is kept as long as the
  sound frames before it had bytes enough; behind silence such an end is left
  out with its group, 5.3 ms as a rule and never more than 32 ms. A file of 15
  KB with 1 000 damaged frames of eight bytes decodes to 6.8 seconds where it
  gave 32. Only streams with many damaged and very short frames are affected,
  and what follows such a stretch comes earlier in the output. What is left out
  is said (`program.silence_left_out`, and `silence_left_out_samples` in the
  JSON report), and the exit code is 7 as before. `info`, `verify` and
  a `compare` of the audio count every frame. See `docs/eac3.md`.
- `--metadata-only` leaves out the same groups. On a damaged file that uses up
  the limit it takes several times the processor time it took.
- **The `player` render of TrueHD at 48 kHz to 7.1.2, 5.1.4 and 5.1.2** pans and
  trims objects on steps of 1/32768 of the room, with a trim factor read from
  the reference renderer's output. This holds for objects with nothing but a
  position, automatic trims, and a stream whose warp mode is `warping` or not
  named; everything else is rendered as before. Over 308 positions of an object
  at rest the largest error falls from about -87 dBFS to -160 dBFS. A first
  sealed exam did not pass; a second, with one change and new positions, did. No
  exam was sealed for moving objects, and film content was not compared in these
  layouts. Samples change by at most -67 dBFS in the streams compared.
- `--format adm` keeps 4 MiB of object events in memory and the rest in a
  temporary file beside the output, which is gone however the run ends. A stream
  of 1.9 million events took 40 MiB where it took 136. The files written are the
  same. A temporary file that cannot be made, written or read ends the run with
  exit code 2 and leaves no output.
- `oadec_engine::api::Pcm::findings` and `Objects::findings` have what is wrong
  with the Matroska or MP4 file the stream was read from, as the exit code of
  `decode` has. A program that adds it by itself with `ContainerTrack::note`
  counts it twice: leave that call out for these two.
- `oadec_engine::source::MkvTrack` is another name of `ContainerTrack`.

### Fixed

- The first problem an object decode or a render names is one its verdict rests
  on. A change of channels that was heard whole, and a dependent substream that
  ended where its part did, are not counted, and were named all the same in
  place of what was wrong.
- The help of a command that reads no track of a file (`rules`, `master-check`,
  `thd-demux` and the like) no longer lists `--track`, which it refuses as
  before. That of `--no-bed-conform` and `--all-events` says that they are of
  ADM too, and that of `--render` how bed channels are trimmed on 9.1.6.
- A decode of JOC objects to files names the source when it cannot open it to
  guard it against being written over.
- A TrueHD Atmos stream whose first Object Audio Metadata payload is broken (it
  has no object element, or it does not fit its declared size and describes
  another number of elements than the major sync) was held to that payload:
  every sound payload after it was refused, so a render, a DAMF and an ADM left
  the objects where the broken one had put them, or silent, and one that moved a
  column had the stream refused. The broken payload is now one error, nothing of
  it is used, and the metadata begins with the next.
- `verify`, `oamd`, `emdf`, `compare` and every decode count the same payloads
  of such a stream and come to the same exit code. A stream whose payloads all
  describe another number of elements than the major sync, the first of them
  broken, was clean and is not (exit 7).
- `object_stream` counts every payload an object decode counts as an error as
  damage, and refuses a first payload that moves a column as the decode does
  (`ColumnMismatch`).
- A Matroska file without a list of tracks, whose `Segment` is of unknown size
  and has another file behind it, is refused for that by name as it is from a
  pipe. A `SeekHead` was followed into the other file. Such a file gave no sound
  before either.
- The warning that a Matroska file goes on after its end is not lost where the
  track is read again and that reader stops at its last byte.
- `decode --format damf`, `--format adm` and `--render` with `--report FILE`
  write the report where the input was renamed or deleted after it was read. The
  run ended with exit 2, no report and an error that named no file, although the
  output was whole; it now ends with the exit code of its verdict. The report is
  still never written over the input, over a file that has taken its name since,
  or over the output. An input whose name is there and cannot be opened still
  fails the report, and the error names both files and says so where the output
  is complete.
- An object output with `--report FILE` names an input that is not there.
- The report of an object output is no longer written over the loss report of a
  later set (`--on-layout-change split --loss-report`) that its name has come to
  lead to.

## [0.23.0] - 2026-12-30

### Breaking

- `oadec_engine::source::Source::named`, `stdin` and `stdin_once` take the
  number of the wanted track, and return `anyhow::Result`.
- `oadec_engine::source::Reader` has the variant `Track`, and is
  `#[non_exhaustive]`: a `match` on it needs a wildcard arm.
- `oadec_engine::Metadata` has a private field and cannot be built outside the
  crate. Its `clean` is of the Matroska file as well.
- `oadec_engine::object_stream`: the variants of `ObjectFinding` that have
  fields (`Branch`, `Duplicate`, `MissedOutput`, `Gap`, `CarrierCrc`,
  `Damaged`) and `ObjectEnd::Stopped` are `#[non_exhaustive]`, so that a field
  can be added to one later without breaking a receiver. Another crate matches
  them with `..`: `ObjectEnd::Stopped { stats, change, .. }`. It can no longer
  build one by its fields.
- `oadec_engine::damf::SPLIT_IS_TRUEHD` is gone: E-AC-3 takes the option too.

### Added

- **E-AC-3 streams that begin with channels and go on with JOC** have the
  outputs of objects. `--render` plays the channels, each at its own
  loudspeaker, and the objects follow at their place (exit 0). DAMF and ADM are
  silent up to the objects and say so (exit 7). Both were refused (exit 2). A
  render of a stream on standard input reads up to 64 MiB ahead for the first
  objects and refuses one with more channels before them; the same stream given
  by its name is rendered.
- `decode --format damf` and `adm` take `--on-layout-change split` for an
  E-AC-3 stream, as they do for TrueHD: every part with JOC objects has a set
  of its own, from its own zero, and the report gives its `stream_start` (frame
  group, byte, sample) and its own `flushed_tail_samples`. The channels between
  are in no set, which is said and is no fault. It was refused (exit 2), and
  the library ignored it.
- `ProgramFrame::departed_substreams`: the substreams that were counted as
  stalled and whose last frame is in this group, with every frame they were
  given come out.
- **The commands read Matroska.** `oadec decode film.mkv --format damf -o film`
  and the other commands that read a stream take the TrueHD, AC-3 or E-AC-3
  track out of an MKV or MKA file themselves, by its name or from a pipe. What
  they write is what they write of the extracted track. `--track N` names the
  track by its `TrackNumber`; without it the only readable track is read, or
  the only default one of several ([`docs/matroska.md`](docs/matroska.md)).
- `oadec info FILE --tracks` lists the tracks of a Matroska file, and which of
  them can be read.
- Reports on a track of a Matroska file have `track`, with what the file came
  to in `container`. A file that is cut or damaged ends the run with exit 7.
- `oadec master-check FILE [--json]` checks a finished DAMF set or ADM BWF
  file by itself, without the stream it came from. It exits with 7 when the
  file breaks a rule of its format, with 0 when there are only warnings or
  nothing to say, and with 2 when it cannot be checked.
  [`docs/master-check.md`](docs/master-check.md) lists the rules and what no
  such check can know.
- For library callers, the crate `oadec-mkv` reads one audio track out of a
  Matroska file, and `oadec_spatial::inspect` is the check behind
  `master-check`.
- `docs/streaming.md` says what a receiver of `oadec_engine::object_stream`
  can rely on: when it is called, in which order, on which axis the samples and
  the payloads lie, where a gap lies (for JOC the `first_sample` of a `Gap` is
  behind its place, which is the `base_sample` of the metadata of the unit it
  names), that damage is told and not muted, that a call delivers one section,
  and what is kept, what can be added and how a breaking change comes. The
  module stays experimental, and what it delivers has not changed.
- An example renderer over the experimental `oadec_engine::object_stream`,
  `cargo run --release -p oadec-engine --example object_render -- input.thd
  output.f32le`: the objects of a TrueHD or E-AC-3 JOC stream to 7.1.4 through
  the public API alone, to begin a renderer of your own from
  (`docs/streaming.md`, *A renderer of your own*). For an undamaged stream it is
  held to `oadec decode --render 7.1.4 --render-timing stream`. It exits with 1
  where the stream has damage or stops, and leaves no file for an input it
  refuses.
- `tools/eac3_reference` works out the stages of an AC-3 and E-AC-3 decode from
  the text of the standard alone. The tests hold the decoder to it
  ([`docs/eac3.md`](docs/eac3.md)).
- The arithmetic of the render is held by tests to bounds derived from its
  formats, and [`docs/render.md`](docs/render.md) says what each step costs.
- `tools/joc_qmf_reference.py --payloads` checks the whole JOC chain from the
  transmitted symbols, with matrices worked out by `tools/joc_reference.py`
  instead of taken from a dump.

### Changed

- A render no longer exits 7 because a part of channels alone has other
  channels than the core of the objects, where all of them are heard: a part of
  5.1, 5.0, 3.0 or 2.0 beside objects with a 5.1.2 or 7.1 core, and of 5.0, 3.0
  or 2.0 beside objects with a 5.1 core; nor because it has the very channels of
  the core. Channels that change inside such a part
  still count, each change once. Nor does it exit 7 because the substream that
  carried the objects ends with them, however long the part of channels is; one
  that is lost between two groups of one part still counts.
  `info`, `verify` and a decode to channels say and return what they did.
- A JOC payload that is not as long as it says, ahead of the first that is
  used, no longer ends a DAMF or ADM output where channels alone follow it: it
  is told (exit 7), and the objects behind them are written. They were refused
  (exit 2).
- Objects with a 5.1.2 or 7.1 core behind a damaged first frame of fewer
  channels are written (exit 7) and no longer refused (exit 2).
- A path that is no regular file, a named pipe for example, is read once:
  `decode` to samples reads it as it arrives, and the other commands that read
  Matroska hold what they read of it in memory.
- The `duration` of an ADM block is the difference of the written times, so the
  blocks of an object no longer overlap or leave a gap of 10 µs. Start times are
  unchanged.
- An E-AC-3 programme whose dependent substreams change places, so that the
  same channels come in another order, is no change of layout any more: the
  output is neither cut nor split, and `verify` finds nothing.
- The documents say how the default render timing, `player`, did in a
  measurement of its own on whole films: it did not pass
  ([`docs/render.md`](docs/render.md#the-player-timing-on-whole-films-round-20)).
  The timing has not changed.
- The programmes of `--programme all` have one limit between them on the
  silence `--fill-missing` puts in, instead of one each.

### Fixed

- `flushed_tail_samples` is no longer longer than the output.
- A DAMF set holds no more than 1 048 576 events that wait for the audio, of
  at most 64 bytes each. A stream that places more ahead of it ends the run
  with exit 2, and no set is left.
- An ADM file whose `axml` chunk would pass the 32 bits of its size field is
  refused by name (exit 2) before the text is too long. It was written with a
  wrong size.
- `tools/object_audit.py` reads a CAF file of open size, checks the byte order
  of its samples, and checks that the blocks of an ADM object join.

## [0.22.0] - 2026-12-29

### Breaking

- **`oadec_engine::render::RenderTo::speakers` and `RenderTo::binaural` set
  `timing` to `RenderTiming::Player`**, `Stream` before. A caller that wants
  the earlier samples of a TrueHD render sets `timing` to `Stream`.
- `api::THREADS_ARE_TRUEHD` is gone; `api::THREADS_NOTHING_TO_DO` is what
  `--threads` says on an AC-3 family stream, which no longer refuses it.
  `ObjectStopReason` has a new value, `JocEnded`.
- `CafWriter::create` is gone: `CafWriter::start` takes the open file and a
  `CafFormat`. `DamfWriter::finish` returns `Result<DamfSummary, DamfError>`.
- New fields in structs a caller fills by name: `VerifyOptions::expected_seconds`,
  `PcmOptions::on_burst`, `fill_missing` and `drop_decoder_delay`, and
  `on_burst` and `fill_missing` of the object options.
  `StreamEvent::ConfigChange` has `dropped_delay`. `AdmError` and the rules of
  AC-3 and E-AC-3 have new values.

### Added

- **The state of a delivery.** `decode --json`, `--report` and the `finish`
  record of `--events` say in one field, `delivery`, whether the output is
  `complete`, `damaged`, `partial` or there is none (`failed`), with the names
  the files have, whether the length is exact, and the parts of the programme
  that are missing. `length.exact` is true only where every finding is known to
  leave the length as it is. Exit codes do not follow from the field
  ([`docs/exit-codes.md`](docs/exit-codes.md)).
- `--json --report -` gives one document for DAMF, ADM and `--render` too.
- The reports of JOC objects give the 1,217 samples at the end that are made
  with silence after the stream (`flushed_tail_samples`). The samples are
  unchanged. A render that ends in channels alone has none, and no such field.
- `decode --drop-decoder-delay` leaves the first 256 samples, the decoder's
  delay, out of a decode of AC-3 or E-AC-3 to samples, so that it lines up with
  the object outputs and `--render` of the same stream. With
  `--on-layout-change split` it does so again where the decoder begins anew:
  where the sampling frequency or the channels of the core change. The reports
  count what was left out in `delivery.length.dropped_delay_samples`. Off by
  default; a TrueHD stream, an object output and `--render` refuse it
  ([`docs/output.md`](docs/output.md)). In the library:
  `PcmOptions::drop_decoder_delay`, and `dropped_delay` in
  `StreamEvent::ConfigChange`.
- `decode --fill-missing` writes silence where access units or frames are
  missing from a TrueHD or E-AC-3 JOC stream, so that sound, objects and
  renders after the place stay in time with the picture. Only a length the
  stream proves is filled, and all the silence together is never longer than
  the sound before it and one place more. Any other place is left as it is and
  told with the reason, in the reports as `unfilled`; so is every place in a
  stream of several programmes. Off by default; a run that fills a place
  exits 7.
- `verify --expected-seconds SECONDS` tells how far an AC-3 or E-AC-3 programme
  is from the length it should have, for streams in which nothing counts the
  frames.
- **The reports of `verify` and `decode` say where frames or access units are
  missing from a stream**,
  by the sequence counter of the JOC payloads or the output timing of a TrueHD
  stream: the byte, the output sample, and the length, or that the length is
  not known. A length is the shortest the counter or the clock allows. `decode
  --metadata-only` of a TrueHD stream names them too, and `verify --json` has
  them in `missing` and `missing_count`, the report of a decode in
  `delivery.length`. No sample, verdict or exit code
  changes.
- `object_stream` tells a dependent E-AC-3 frame that would not decode, and the
  gaps that only the counter or the clocks show, with a byte count of 0. Both
  count in `ObjectStats::errors`, so a stream that `verify` finds clean may
  have errors there.
- `timing::Branch::stopped_before` says that the access units before the
  restart header of a jump stopped arriving, or that one of them came after its
  output time at an unchanged peak data rate.
- `decode`, `verify` and `--metadata-only` name the place where access units of
  a TrueHD stream are missing, from the arrival times, with the samples that
  rest on the missing units: a decode on stderr and in `delivery.suspect`,
  `verify` in its report and, with `--json`, in `suspect`.
- `decode --on-burst mute|keep`. `mute`, the default, silences a burst between
  such a place and the next restart header; `keep` writes it as decoded.
  Nothing is muted where the lossless check of that header holds over the
  samples: the place is then reported as `sound`, and the exit code stays.
- The report of a render gives the clipped samples, the peak and the gain that
  avoids clipping, the render timing, and the dialogue level of a TrueHD
  presentation, which is not applied.
- An AC-3 or E-AC-3 stream that begins inside a frame is read; it was refused
  with exit 2. `decode`, `verify`, `emdf` and `oamd` tell the bytes before the
  first frame and exit 7.
- `--render` plays the channels of an E-AC-3 stream where its JOC objects end
  and a part without objects follows, each at its own loudspeaker and the
  level it is coded at, and the objects again where their own metadata first
  places them, with their own trims and bed distribution. The run tells of a
  warp mode that is missing there or another than the output has.
- `oadec_render::Renderer::begin_anew`: the elements of a render are those of
  another programme from a sample on, and nothing of where they were or how
  loud holds.
- `oadec_emdf::container::first_bytes`, `Oamd::parse_program` and
  `Program::is_of`: a look at the payloads of a frame without a parse of them
  all.
- `verify` tells of a JOC payload that is missing (`joc.missing_payload`), of
  JOC objects that end, begin or change their layout inside a stream
  (`joc.program_change`), of payloads that no frame declares
  (`joc.undeclared`), and of a second EMDF container that does not open
  (`emdf.broken_container`). All four are errors (exit 7).

### Changed

- **`decode --render` of a TrueHD stream uses the timing measured on Dolby
  Reference Player (`--render-timing player`) by default.** The samples of these
  renders change; `--render-timing stream` gives those of 0.21.0 byte for byte,
  but for the bursts now muted in a damaged stream. E-AC-3 JOC renders, channel
  decodes, DAMF, ADM and event dumps are unchanged. In a sealed exam on eight
  unseen films the old default met the criteria on seven and failed on the one
  measured from end to end, 1598 of 1608 windows, so the exam did not pass.
  `player`, measured beside it for information, met them in every window of all
  eight. See [`docs/render.md`](docs/render.md#the-sealed-films-of-round-19).
- **Output files are replaced only when they are whole.** Samples, renders, DAMF
  sets, ADM files, reports and rewritten streams are written to a new file
  beside the output and moved onto its name at the end. A run that fails or is
  killed leaves the earlier file as it was. Output that lacks a part of the
  programme (the decode could not go on, it stopped where the channels or the
  sampling frequency changed, or the input was cut) is kept as
  `film.partial.wav`, or as the DAMF set `film.partial`, with the exit code it
  had before. The disk holds the old file and the new one until the move. While
  a set of files is moved, the earlier ones are kept as
  `<name>.oadec-old-<process>-<n>`; a run killed at that moment leaves them
  there ([`docs/output.md`](docs/output.md)), and never a DAMF set of old and
  new files together. An output that takes the place of an earlier one is forced
  to the disk first, which takes longer: 0.07 s for 69 MB of samples and 0.19 s
  for a DAMF set of 199 MB on the disk measured. Where one run writes several
  files that replace earlier ones (`-p all` without a report, `thd-demux
  --core`, `split --loss-report`), all of them are on the disk before the first
  is moved, so that one that cannot be written leaves every earlier file.
- `--json` writes one document at every exit code once the command has started;
  a run that fails says why in it. With `--report -` the summary in text goes to
  standard error.
- A stream that carries other programmes and not programme 0 ends `info`,
  `verify` and `decode` with exit 2 and the programmes it carries. They exited 0
  and said nothing of use.
- `decode --metadata-only` of a TrueHD stream with an invalid branch exits 7, as
  the decode with audio does, where it exited 0.
- `--json` with `--dump` (`emdf`, `oamd`) or `--markdown` (`rules`), which wrote
  text beside the document or in its place, is refused with exit 2.
- The report of an object output or a render takes its name only once it is
  whole.
- Reports, `repair`, `thd-demux`, the `eac3-*` commands and `atmos-author` say
  when a new file of theirs could not be removed after a failed write. A decode
  that fails gives its error every line about such a file, or about the partial
  output it kept.
- A `--metadata-only` decode that fails leaves no file. It could take away an
  earlier set.
- An output whose name another output of the command could take for its partial
  file is refused, exit 2. So is one that standard output is redirected to.
  Two names that other programs keep to themselves, so that neither can be opened
  to tell whether they are one file, are refused as well.
- `eac3-joc-config`, `eac3-joc-offset` and `repair` exit 2, and leave the
  earlier file, where the input holds nothing they work on.
- **An AC-3 or E-AC-3 stream whose sampling frequency changes part way no
  longer comes out as one file at the first rate.** The output ends at the
  change and the run exits 7; DAMF and ADM outputs end there too. With
  `--on-layout-change split` it goes on in a new part at the new rate, and the
  run exits 0 where nothing else is wrong. `verify` reports the change as
  `program.rate_change`. A damaged first frame that is decoded all the same
  (AC-3, or `--on-crc-error decode`) says the rate of the output, which ends at
  the next sound frame of another.
- The notice of a render with intermediate spatial format objects says that the
  matrices ETSI publishes for AC-4 are not applied, and no longer that no public
  source exists.
- A DAMF set no longer holds events at or after the end of its audio. They are
  dropped and counted as `event-beyond-end-dropped`, as in an ADM file, also
  with `--metadata-only`.
- DAMF and ADM no longer hold an event that only says again what the output
  already says, after an update without timing. A DAMF set no longer holds an
  event without a field, for a change of an object's depth or height alone.
- `verify` warns of position code 63 (`oamd.reserved_value`,
  `evo.oamd_reserved_value`), and the step of the extended object element is
  applied before the position is limited to the wall.
- The loss ledger counts an `oa_md_version_bits` other than 0 and the reserved
  bits of the trim element as `reserved-data-dropped`.
- `oamd` counts a change of programme only where the elements change.
- An E-AC-3 object decode names a metadata payload it refuses as the first
  problem.
- A TrueHD decode in which a burst after missing access units was muted exits 7.
- The summary of a decode counts the lossless checks that were skipped.
- The warning of a 32-bit float render over full scale gives its peak and gain.
- DAMF output, with `--metadata-only` too, and ADM output end where the JOC
  objects of an E-AC-3 stream end or become others (another downmix
  configuration, number of objects or programme): the files are partial, and the
  run exits 7. Before, the sound after the change went to the wrong columns
  under the name asked for. A render ends at such a change too, but not where
  the objects only end.
- `--threads` on an AC-3 or E-AC-3 stream says that it changes nothing, and
  exits 0; it was refused.
- Decoding and rendering TrueHD takes 2 to 6 % less time. Decoding E-AC-3 to
  channels takes up to 2 % more, and `--metadata-only` of a TrueHD stream up to
  4 % (under 2 ms) more.

### Fixed

- `decode --core-only` follows the channels of the core, not those of the
  programme: where it stops or splits, in its exit code and in every report. A
  dependent substream that leaves the programme is no fault there, and
  `compare --core-only` gives the same verdict.
- Of two JOC payloads in one frame the first is used, as `emdf.payload_frequency`
  says, and a reserved second one is a fault of an object output as it is for
  `verify`.
- An object output that ends at a change of rate gives the duration of what was
  written, and counts neither bytes nor faults behind it.
- `compare` no longer reports a match when the reference holds bytes after its
  last whole sample of every channel. On an AC-3 or E-AC-3 stream it reports
  none either when a sample of either side is not a finite number, when the
  programme compared has no sample, or when the sampling frequency changes part
  way. It says how many and where, and exits 7. A `--reference-skip` past the
  end of the reference exits 2 for either family.
- A DAMF header writes a file name in quotes where YAML would read it as
  something else: `film #1` was read as `film`.
- `split` refuses a `--loss-report` that is one of its own outputs.
- `emdf` places the first problem: where a checksum fails, "First problem" and
  `first_error` name the frame, as `verify` does, instead of the number of
  failed checksums.
- `emdf` keeps a clock for each programme. With more than one programme in an
  E-AC-3 stream, event times and the sample positions of `--dump` ran ahead by
  the frames of the other programmes.
- An object output no longer panics where the system gives no thread to write it
  on.
- TrueHD: `max_bits` counts the sign. A stream whose samples need one bit more
  than it states, or that holds -1 where it states no bits, was passed as
  clean; `verify --decode` and `decode` now report it (exit 7). None of the
  206 621 sections of real streams measured is over it.
- TrueHD: a length damaged in the last 8 KiB of a stream no longer hides the
  whole units behind it, and a major sync that states no substreams, or more
  than four, is not locked onto: a stream behind one is decoded (exit 7) where
  `decode` stopped (exit 2).
- TrueHD: a restart header in a later block of an access unit draws the dither
  from its own seed. Blocks past the end of the access unit, and matrix deltas
  that do not fit 32 bits, are refused; an output shifted past 32 bits is held
  to the nearest value and counted against `max_bits`.
- `thd-demux` no longer writes bytes of neither stream into the `.thd` or the
  core: they are left out and counted. A damaged access unit is kept, and the
  number of them is said. A file in which no major sync holds is refused (exit
  2). Every access unit is checked now, in fewer cycles than the split took
  without it.
- `tools/bench.py` reports a reference decoder that fails after its first run.
- `decode --start` named its first sample 40 samples late (at 48 kHz) for every
  repeated access unit before it. The samples it wrote were right.
- `object_stream` gave a group whose metadata carrier failed its checksum and
  did not decode the status `Valid` under `OnCrcError::Decode`, and did not
  tell the damage of its core.
- `object_stream` gave a TrueHD gap a length where the clocks do not settle
  one.
- `verify` reads the timing of a restart header in any block of an access unit.
- The decoder buffer that `verify` reports follows a change of the stream's
  configuration.
- `verify` reads the objects of a whole dependent substream beside an
  independent frame that does not decode; it told of a gap in their sequence
  that was not there.
- A JOC payload whose length is not what it says is no longer used: the
  matrices of the frame before hold. Its sound could be 7 dB too loud for the
  length of a frame.
- A frame that lost its JOC payload is told by `decode` (exit 7) and no longer
  read as a gap in the sequence, after which the objects ramped from silence.
- `verify` holds the complexity index of a frame to the object metadata of
  that frame, not of the first one.
- Frames of channels ahead of the first that declares JOC are no longer
  reported as frames that lost their EMDF container.
- A JOC payload with a reserved `joc_ext_config_idx` that opens an output is
  held to: an output ends where the payloads after it are laid out in another
  way.

## [0.21.0] - 2026-12-26

### Breaking

Changes to the library's public items. The command line is not among them.

- **New public fields**: `undecoded_crc_failures` in `oadec_eac3::ProgramStats`
  and `header_lost` in `oadec_eac3::Decoded`. Code outside the workspace that
  builds one with every field named must name them.
- **`oadec_engine::pipeline::UnitRef` has a field of its own crate**, so code
  outside it can no longer build one, or match one without `..`.
- **`oadec_render::binaural::SAME_ANGLE` is in degrees**, 1e-9. It was a
  difference of cosines, 1e-12.

### Added

- `--render binaural` warns, in one line on standard error, of the virtual
  loudspeakers more than 15 degrees from the measured direction they take, and
  `--json` and `--report` list the direction each takes in `hrir_directions`.
  The samples and the exit code are unchanged.
- `oadec_eac3`: `Decoded::header_lost` and `ProgramDecoder::headers_lost` tell a
  syncframe concealed because its header does not read from one whose CRC
  fails.
- `oadec_joc`: `JocDecoder::reconstruct_object` reconstructs one object of a time
  slot; `reconstruct` does so for all of them, as before.

### Changed

- Decoding the objects of an E-AC-3 JOC file is about 1.45 times as fast,
  measured against 0.20.0 on five streams, to DAMF, ADM and `--render`, on a
  processor of twenty cores. The core is decoded ahead on a thread of its own,
  and the objects of a frame are shared among three threads. From a pipe the
  objects are shared and the core is decoded as the stream arrives, which was
  1.16 times as fast. On one core the time is as it was. No more of a stream is
  read than before when it is refused early, and the output is unchanged.
- Every function of the program starts at a multiple of 64 bytes
  (`.cargo/config.toml`), so that a change elsewhere moves the time of a command
  less. The Windows program is 4% larger for it. The output is the same.
- `--render binaural` is no longer experimental. It is a virtual 7.1.4 through
  the HRIR set you give, held to a separate computation of the same fold; it is
  not a copy of Dolby's headphone sound
  ([`docs/render.md`](docs/render.md#the-binaural-exam-of-round-18)).
- The Linux arm64 and macOS arm64 archives are no longer called experimental. CI
  builds them and runs the test suite on both; the macOS build has not been run
  on physical Mac hardware.
- Where a set measures two directions within about 0.0001 degrees of the same
  angle from a loudspeaker, the nearer one is taken. The first of the two was.

### Fixed

- An E-AC-3 syncframe whose header does not read keeps its place. A damaged sync
  word, a reserved field or a wrong frame size used to shorten the programme by
  the frame, and a size too large took sound frames with it. `decode` now
  conceals such a frame, as it does one with a failed CRC, where the checksum of
  its body or the frame sizes of a steady stream prove that it is there. So it is
  where the damaged header reads as that of another substream or of AC-3; one
  programme used to lose the frame and another to gain it. The frame is reported
  as a sync error with its bytes skipped, and the exit code is 7. This holds for
  files, pipes, every programme and the object outputs. `--on-crc-error decode`,
  `verify` and streams of AC-3 alone are as they were.
- A sound E-AC-3 syncframe is no longer dropped because no sync word follows it,
  once the first access unit is known.
- A decode of E-AC-3 to standard output no longer ends at an access unit that
  lacks a dependent because of damage, where no sync word follows the frame
  before the damage. The samples go on, with silence in the channels the access
  unit does not carry. It still ends where a dependent that is dropped has kept
  its sync word, and where the channels of the core itself change.
- A stream of AC-3 or E-AC-3 whose coded channels change keeps its length. The
  frame that waited for transient pre-noise processing was dropped at every such
  change (1536 samples with six-block frames), and the groups after it were
  numbered one early. It now comes out with its own channels before the new
  layout. A stream whose channels do not change decodes to the same bytes.
- `verify` and `info` report the failed checksum of a dependent E-AC-3 frame
  that will not decode either: `substream.crc` beside `substream.decode`. Only
  the decode error was counted, there and in an object output or a render made
  with `--on-crc-error decode`. The verdict, the output and the exit code are
  the same.
- `emdf` and `oamd` count the failed checksum of a frame they cannot parse, of
  the independent substream or a dependent one. It was reported as unparsed
  alone. The first problem `emdf` names can now be the failed checksum. The exit
  code is the same.
- A DAMF set now writes `rampLength: 0` for a change without a ramp that follows
  a restatement without timing. The line was left out, and a reader went on with
  the ramp before. None of the 380 object streams compared changes.
- `docs/schemas/decode-report.schema.json` also covers the object that
  `decode --programme all` and `decode -p all` write with `--json` and
  `--report`. The output is unchanged.
- `docs/schemas/loss-report.schema.json` allows the policy of `--joc-compat
  dolby-unmuted`, which it refused. The output is unchanged.
- `tools/bench.py` and `tools/cov_regions.py` no longer empty and remove the
  folder given with `--tmp`, whatever it held. Each works in a folder of its own
  inside it. `tools/damf_key_probe.py` refuses a variant whose name is not that
  of a folder inside the output folder. The program was not affected.

## [0.20.0] - 2026-12-24

### Breaking

Changes to the library's public items. The command line is not among them.

- **`oadec_truehd::timing::Branch` has the new fields `output_delta` and
  `delivery_shortfall`, `RestartTiming` has `missed_output`, and
  `oadec_engine::scan::BranchReport` has `first_suspect_unit` and
  `shortfall_samples`.** Code outside the workspace that builds one with every
  field named must name them.
- **`oadec_spatial::LossKind` has six new kinds** for what a render does not
  apply, and `oadec_render::Renderer::set_bed_distribution` returns a
  `BedDistributionLoss` instead of a count.
- **`oadec_truehd::RuleId` has two new variants**, `TimingSameRateJump` and
  `TimingMissedOutput`, and `RuleId::ALL` is two longer. The enum is not
  `#[non_exhaustive]`: a `match` outside the workspace must take the new ones.
- **The E-AC-3 `Decoder` and `ProgramDecoder` conceal a syncframe whose
  checksum fails**; they used to decode it. `Decoder::set_on_crc_error` and
  `ProgramDecoder::with_crc_policy` with `OnCrcError::Decode` bring that back.
- **New fields for that concealment**: `on_crc_error` in
  `oadec_engine::api::PcmOptions`, `eac3::DecodeOptions` and
  `eac3_objects::JocOverrides`; `crc_concealed` in `oadec_eac3::Decoded`;
  `offset`, `leading_silence`, `leading_crc_frames` and `unresolved_crc` in
  `oadec_eac3::ProgramFrame`; `unassigned_crc_syncframes` in
  `oadec_engine::stream::EveryEnd`. Code outside the workspace that builds one
  with every field named must name them.

### Added

- `verify` and `decode` of TrueHD warn with `timing.same_rate_jump` where the
  output clock jumps at a valid branch and the peak data rate stays the same,
  and with `timing.missed_output` where an access unit arrives after its
  output time and nothing else has failed. Neither changes the exit code by
  itself; `verify --fail-on warning` fails on them. JSON reports of object and
  render outputs count them in `timing_warnings`.
- `decode --on-crc-error conceal|decode` chooses what an E-AC-3 syncframe
  whose checksum fails becomes. `decode` is what every version before did.
- `oadec_engine::object_stream`, an experimental reader in the library that
  hands out the object samples of TrueHD Atmos and E-AC-3 JOC and their typed
  metadata as the stream arrives, without writing a file. What it says of
  damage is not a conformance verdict; `verify` gives that. See
  [docs/streaming.md](docs/streaming.md).
- `tools/object_audit.py` holds a written DAMF or ADM file against that
  reader: every sample, event time, position, gain and declared loss. It
  changes nothing in what `oadec` writes.
- `decode --render` says when it does not apply an object's size, zone
  constraint, elevation disable, snap or screen factor, or the trim bypass of
  an object or bed channel, on standard error and in the reports. The sound is
  the same as before. Two of these say why a bed's distribution flag has no
  effect; they replace `bed-distribute-dropped` in the reports of a render,
  which said so of flags the render does follow as well.
- JSON reports have `crc_concealed_syncframes`, the E-AC-3 syncframes replaced
  by silence, and `decode --programme all` has `unassigned_crc_syncframes`,
  those that name no programme. A branch in the report of `verify` has
  `first_suspect_unit` and `shortfall_samples` where a unit arrived too late:
  the first such unit and by how many samples.

### Changed

- **An E-AC-3 syncframe whose checksum fails is concealed**: its place is
  silent, joined to the frames beside it without a step, as TS 102 366 asks.
  It used to be decoded as it was, which is closer to the undamaged sound
  where only a bit is wrong and can be a burst of 17 times full scale where
  more is. The length stays, metadata from the damaged frame is not used, and
  the exit code is 7 as before. A stream whose every checksum is wrong gives no
  sound; `--on-crc-error decode` decodes it. AC-3 is as it was. See
  [docs/eac3.md](docs/eac3.md).
- A TrueHD stream cut or joined at the same peak data rate, so that access
  units arrive too late for their output time, is `timing.invalid_branch`,
  exit 7. Such a cut could pass as a valid seamless branch, with wrong samples
  after it and exit 0. See [docs/truehd.md](docs/truehd.md).
- A TrueHD timing check starts again at a new sampling rate, so
  `decode --on-layout-change split` no longer exits 7 only because the two
  parts' clocks do not meet there.
- `oamd` of an E-AC-3 stream takes 13 to 37 % less time on the eight streams
  measured, and `info`, `emdf` and `verify` 14 to 21 % less on two of them: a
  report that needs no sound no longer works out the coefficients. What they
  say is the same, byte for byte.
- The ADM loss report counts the ramps of an object's last events when the
  file leaves those events out because nothing else in them changes, so
  `ramp-replaced` can be higher than before. The file and the exit code are the
  same.

### Fixed

- `repair` makes the segment trailer of a TrueHD unit whole in one pass. A
  checksum it wrote could spell the word that marks a trailer, which only a
  second run then saw.

## [0.19.0] - 2026-12-23

### Breaking

Changes to the library's public items. The command line is not among them.

- **`oadec_truehd::decoder::DecodeStats` and
  `oadec_engine::verify::PresentationChecks` have the new field
  `matrix_bypass_differences`.** Code outside the workspace that builds one
  with every field named must name it.

### Added

- `verify --decode` says when masking a bypassed `0x31EC` matrix sum of a
  TrueHD object substream would change the output of the matrix, with the
  count and the first access unit, in text and as `matrix_bypass_differences`
  in JSON. It has no effect on the verdict. The library has the same in the
  new field `DecodeStats::matrix_bypass_differences`.

### Changed

- `--render 5.1.2` and `5.1.4` of a stream whose warp mode is Lo/Ro fold the
  surrounds from the 7.1.2 or 7.1.4 render, as Dolby's renderer was measured
  to. In films the surrounds were up to 2.6 dB off before. A bed with its
  distribution flag set is folded in the same way on `2.0`, `5.1`, `5.1.2`
  and `5.1.4`, where the flag had no effect.
- `--render 2.0`, `5.1`, `5.1.2` and `5.1.4` of a stream whose warp mode is
  Pro Logic IIx fold objects, bed channels and distributed beds from the 7.1
  layouts with the measured shares, √3/2 and 1/2. The 5.1 and 2.0 used -1.2
  and -6.2 dB and routed most beds by table 6 of TS 103 448; 5.1.2 and 5.1.4
  were not folded. The library's `BedMode::Cartesian` and
  `BedMode::MappingRules` take the same shares on 5.1 and 2.0.
- `--render` trims an object below ear level as at ear level, as Dolby's
  renderer was measured to. It took the height below as a height above.

Neither of the two sealed exams behind these three changes passed as a whole.
[docs/render.md](docs/render.md#the-surround-fold-of-loro-and-pro-logic-iix-round-16)
says which checks failed and why, and what the measurements do show.

## [0.18.0] - 2026-12-22

### Breaking

Changes to the library's public items. The command line is not among them.

- **`oadec_engine::render::RenderTo` takes `timing`**, `RenderTiming::Stream`
  in its speaker and binaural constructors. Code outside the workspace that
  builds it with every field named must name it.

### Added

- `decode --render --render-timing stream|player` selects TrueHD render
  timing. `stream` is the default and uses exact sample positions and ramp
  lengths. `player` follows the timing measured on Dolby Reference Player
  at its default setting. E-AC-3 JOC uses stream timing in either mode.
  See [docs/render.md](docs/render.md#render-timing).

### Changed

- `--render` honours the OAMD bed distribution flag for the bed sets it was
  measured on: 9.1.6, and the side surrounds of beds without a back pair on
  7.1, 7.1.2, 7.1.4 and binaural. An unmeasured bed set keeps its ordinary
  routing and the render says so. Streams without the flag render as before.
  See [docs/render.md](docs/render.md#bed-channel-distribution).
- `--render` places wide (Lw, Rw) and top middle (Tsl, Tsr) bed channels as
  Dolby's renderer was measured to on 5.1 to 7.1.4: panned at their nominal
  positions and trimmed there, by the stream's warp mode, Pro Logic IIx
  included. Binaural follows from that. Table 6 of TS 103 448 decided them
  before.
- `--render` fades each element in over its first ramp, from silence, for
  TrueHD Atmos and E-AC-3 JOC. It started at the full level before.
- `--render 9.1.6` applies a stream's own trims to its bed channels, each at
  its nominal position, and splits the side channels of a 7.0 bed as those of
  a 7.1 bed when the distribution flag asks for it, as Dolby's renderer was
  measured to. Beds without trims of their own render as before.

### Fixed

- Output, report, event log, trace and HRIR names that lead to the same file,
  or to the input, are refused before anything is opened. This covers a file
  redirected to standard input, generated channel and part names, hard links
  and Windows data streams, and the `atmos-author`, `thd-demux`, `repair` and
  E-AC-3 rewrite commands. Some of these used to overwrite the input or an
  output and exit 0. See [docs/output.md](docs/output.md).
- TrueHD object events and their ramps at 88.2 and 96 kHz are placed on the
  stream's own sample clock in renders, DAMF, ADM and event listings; they
  were early and short before. Measured at 96 kHz, applied to 88.2 kHz by
  the same rule.
- OAMD trim code 14 is read as -15 dB, as Dolby's player plays it; the
  published table gives -16 dB.
- TrueHD: a substream that codes no channel of its own, only a matrix, is
  decoded instead of refused as damaged.
- TrueHD: the sum of a `0x31EC` matrix that sends bypassed bits is no longer
  cut to the quantiser step, as Dolby's player gives it. See
  [docs/truehd.md](docs/truehd.md#a-bypassed-bit-over-a-quantiser-step).

### Documentation

- The documents, the recorded evidence and the media tests name real streams
  by a neutral code (`title-037`) and carry no local paths. Every recorded
  SHA-256 of a file whose text changed was computed again. Measured figures
  are as they were.

## [0.17.0] - 2026-12-21

### Breaking

Changes to the library's public items. The command line is not among them.

- **`oadec_engine::damf::Options` (the same type as `api::ObjectOptions`)
  takes `metadata_only`**, `false` in `Options::default()`. Code outside the
  workspace that builds it with every field named must name it.

### Added

- `decode --format damf --metadata-only` writes the header and the object
  metadata of a DAMF set without decoding audio, for TrueHD Atmos and
  E-AC-3 JOC. See [docs/output.md](docs/output.md#damf-metadata-only).
- `decode --events` and `verify --events` write progress, warnings, errors
  and the exit code as JSON Lines, to a file or to standard output. See
  [docs/streaming.md](docs/streaming.md#machine-readable-progress-and-delivery-reports).
- `decode --json` and `--report` describe DAMF, ADM and `--render` outputs.
- CI compares synthetic PCM, WAVE, DAMF and 7.1.4 render outputs with shared
  hashes on Windows, Linux and macOS, and builds the documentation of the
  whole workspace. A release checks the architecture of each binary.

### Changed

- **`--render 9.1.6` is no longer experimental for TrueHD Atmos and E-AC-3
  JOC.** On held-out titles, 29 of 30 TrueHD windows and all 20 JOC windows
  passed. See [docs/render.md](docs/render.md#the-truehd-exam-of-round-14).
- **`--render 9.1.6` places objects at measured ceiling targets**: the front
  and rear tops of 7.1.4 and the middle tops of 7.1.2. Outputs with sound in
  the ceiling change. Bed channels and every other layout are unchanged. See
  [docs/render.md](docs/render.md).
- AC-3, E-AC-3 and JOC transforms, transient fades and the integer dB gains
  of the renderer use fixed coefficients on every platform: those the Windows
  build of 0.16.0 computed with FMA3. Windows output is unchanged there. The
  renderer still uses the sine and power functions of the system, so a render
  is not promised to be the same bytes on every platform.
- A decode to samples opens its output after it accepts the input stream.
  An input that cannot be opened, or that holds no stream, leaves an existing
  output file as it was.
- `oadec_spatial::remove_taken_back` leaves a name that is no longer a plain
  file and returns a line that says so.
- The README is shorter. The detailed status, verification and limits are in
  [docs/status.md](docs/status.md).

### Fixed

- Mixed object updates in E-AC-3 JOC streams read the position, zone, size
  and screen-reference flags in their measured bit order. Affected streams
  could not be rendered or exported, or gave wrong object metadata. Streams
  without such updates decode as before.
- A decode refuses an output, or a report, that is the named input file,
  through a link as well. The library's object decodes refuse it too.
- A failed render takes back its unfinished files when closing them fails.
- A panic of the reader thread is returned as a decoding error.
- `tools/mutants.py` keeps the Cargo log when its baseline tests fail.

## [0.16.0] - 2026-12-19

### Added

- A synthetic TrueHD timing test for an exact-fit seamless branch and a
  previous access unit one word over capacity.
- The TrueHD notes describe two observed object startup refusals and the
  changes that let the other player open the tracks.

### Changed

- **`--render` of TrueHD Atmos to 2.0, 7.1, 5.1.2, 7.1.2 and 5.1.4 is no
  longer experimental.** All 36 held-out windows passed in each layout.
  See [The TrueHD exam of round 13](docs/render.md#the-truehd-exam-of-round-13).
- **`--render` of E-AC-3 JOC to 7.1, 5.1.2, 7.1.2 and 5.1.4 is no longer
  experimental.** All 20 held-out windows passed in each layout. See
  [The E-AC-3 JOC exam of round 13](docs/render.md#the-e-ac-3-joc-exam-of-round-13).
- The `decode` help explains that a sample output file replaces an existing
  file and is opened before the input: an input that cannot be opened leaves
  it empty, and one with no stream has it removed.
- When streaming decode ends early, it asks the reader to stop and joins it
  only if it has already finished. As before, a silent pipe does not delay
  the exit.

### Fixed

- Report each output file once if a failed write cannot remove it.
- Show the AHT coupling fill only after an E-AC-3 object decode or render
  accepts its input.
- TrueHD read-ahead counts allocated access-unit buffers and sections still
  waiting for the decoder.
- The worker panic hook is installed once, and a decode that recovers from
  a silenced worker panic reports it once.

## [0.15.1] - 2026-12-17

### Added

- Experimental macOS arm64 and Linux arm64 release archives, tested only in CI.

## [0.15.0] - 2026-12-16

### Breaking

Changes to the library's public items. The command line is not among them.

- **`oadec_engine::api::PcmOptions`, `api::ObjectOptions` (the same type as
  `damf::Options`) and `decode::Options` take `threads`**, the threads of a
  TrueHD decode. Code outside the workspace that builds one with every field
  named must name it.
- **`oadec_spatial::remove_taken_back` returns the line of a file it could
  not remove (`Option<String>`) instead of printing it, and `DamfError` has a
  new variant `NotTakenBack`** that `DamfWriter::create` returns with the
  files of a half-made set it could not remove. The engine carries such lines
  with its error, in an `api::NotTakenBack` that `output::carrying` puts on
  top of it: `api::not_taken_back(&error)` gives them, `output::causes`
  walks the chain beneath them, and `PcmFile::given_up()` hands over those of
  a file. A `PcmFile` or object sink dropped without handing them over still
  prints them on standard error. What the command line writes, and in what
  order, does not change.
- **Some defaults of the library change, with nothing to see when building.**
  `AhtCouplingFill::default()` is now `Dolby`, and so is the fill that
  `Decoder`, `ProgramConfig`, `Frame::parse`, `PcmOptions` and the options of
  an object decode take when none is given; and `render::downmixes` and
  `render::RenderTo::follows_warp` are now true of 5.1.2 and 5.1.4. What is
  decoded or rendered changes; see *Changed*.

### Added

- **`decode --threads N`**: a TrueHD presentation decoded on N threads (1 to
  16, the decode's own among them; 1 when absent, and no thread is begun
  then). To samples, DAMF, ADM and with `--render`, from a file or standard
  input. What is written, what is said and the exit code do not depend on N.
  On the streams measured, 16 channels to PCM take 0.47 of the time with
  `--threads 3`, and no more than 1.02 of it on one processor. More than three
  gain little. What is held for them is bounded: at most 44 MiB more on the
  lawful streams measured, at 16 threads. Presentation 0 is decoded on one
  thread whatever N is; `-p all` and an AC-3 or E-AC-3 stream refuse the
  option (`docs/truehd.md`).
- `oadec_truehd::Section`, with `Decoder::give`, `Decoder::wants_section`,
  `Decoder::spent` and `Section::bytes_a_unit`: a run of access units decoded
  apart from what is before it. `Segment::is_sound`.
- `oadec_engine::threads`: `MOST_THREADS`, and `quiet_threads`, which a
  program may call once so that a panic in a thread of a decode is told once,
  by the thread that called the decode. The library itself sets no panic
  hook. `api::THREADS_ARE_TRUEHD`.
- Two fuzz targets, `truehd_threads` and `truehd_threads_repaired`.

### Changed

- **The default decode of some E-AC-3 streams changes.** The coefficients
  without bits of a coupling channel coded with the adaptive hybrid
  transform take the dither Dolby Reference Player 4.3 was measured to draw
  there: `--aht-coupling-fill dolby` is the default, of `decode` and of the
  library (`AhtCouplingFill`, `Decoder`, `ProgramConfig`, `Frame::parse`,
  `PcmOptions`, the options of an object decode), and no longer
  experimental. `--aht-coupling-fill none` gives the decode of 0.14.0 byte
  for byte, and `--no-dither` draws nothing whichever is chosen. In an exam
  sealed beforehand the coupled band of the centre came 47 to 71 dB closer
  to Dolby's decode on seven of seven 5.1 streams at 256 kbit/s; on six 2.0
  streams at 128 kbit/s no harm was seen, and no gain is claimed. Not
  measured: 7.1 with dependent substreams, and enhanced coupling, which
  takes no fill. `compare`, which has no such option, takes the fill too: a
  reference decoded with `none`, or by 0.14.0, is no longer equal to it on
  such a stream, and differs at the level of the dither. The line on stderr
  is said only where the option is given. Of the 127 streams of the corpus
  nine change. On a stream the fill changes, `decode` and `verify` take 2 to
  3 per cent more time than in 0.14.0 (measured on a short stream: about
  3 ms); `decode --aht-coupling-fill none` is as quick as 0.14.0.
- **`decode --render` of a TrueHD stream to 5.1 and 7.1.4 is no longer
  experimental.** Round 12 set it against Dolby's renderer on titles held out
  from the making of the renderer, by rules sealed beforehand: 18 of 18
  windows of 30 seconds passed in each of the two layouts. 2.0 stays
  experimental: 15 of 18 passed, and one window fell below the 25 dB the
  rule allows any window. Dolby's reference refused to give the objects of
  9 of the 18 titles chosen, so 18 of the 24 planned windows were measured,
  the fewest the rule accepts. The other layouts stay experimental. What a
  render writes is unchanged; the help of `--render`, the README and
  `docs/render.md` (*The TrueHD exam of round 12*) say the split.
- A decode of a stream as it arrives writes everything read before a read
  error but the access unit the error cuts, and then gives the error. How
  much came out used to depend on how far the checks were behind. A stream
  that breaks off inside its first 64 KiB still gives the error and no
  samples.
- **`--render` pans the top loudspeakers where Dolby's render has them**: at
  15/62 and 47/62 of the room and not at 0.25 and 0.75, the figures TS 103 448
  annex A prints. It changes the top loudspeakers of 5.1.2, 5.1.4, 7.1.2 and
  7.1.4, and binaural. The quiet side of a pair was up to 5.7 dB too low,
  counting the loudspeakers the old render had above −35 dB, and up to 11.5 dB
  too low below that. The one coefficient was fitted to Dolby's output and
  then confirmed on new material: 40 points, within 0.0082 dB
  (`docs/render.md`, *The top targets*).
- **`--render 5.1.2` and `5.1.4` follow the stream's warp mode**: under
  `normal` the surrounds are panned at the back of the room for objects, as
  Dolby's render has them, and not at the side. An object below the ceiling
  can change by up to 11.7 dB on the loudspeakers the old render had above
  −35 dB, and front loudspeakers it left silent now play, at up to about
  −5 dB of the object, as they do in Dolby's render. Bed channels, the top
  loudspeakers and the render of streams of another mode are not changed by
  this: under Lo/Ro and Pro Logic IIx the surrounds stay at the side, and
  Dolby's Lo/Ro was seen to differ. Measured on E-AC-3 JOC; applied to TrueHD
  by inference (`docs/render.md`, *The surrounds of 5.1.2 and 5.1.4*).
- With these two layouts `--warp-mode` is now taken, and the render says which
  mode it followed. A stream that declares no mode is read as warping, with
  the surrounds at the side as before, and the run now says so in a `note:`; a
  mode given that is not the stream's is counted as `approximations: 1 warp
  mode setting`; and a render from standard input looks for the mode in at
  most the first 64 MiB of the stream, as 5.1 and 2.0 do
  (`docs/streaming.md`). In the library, `render::downmixes` and
  `render::RenderTo::follows_warp` are now true of 5.1.2 and 5.1.4 too, which
  are no downmix but follow the warp mode; the name of the first is kept.
- **`verify --require-profile atsc` and `cmaf` take a `convsync` of 1 inside
  an access unit for the beginning of the next.** The first access unit cut
  this way is named with the blocks it has, and after a lost syncframe the
  access units are counted again from the next `convsync`, where every later
  one used to be counted out of step. Streams of six blocks a syncframe, which
  carry no `convsync`, are judged by this as before (`docs/eac3.md`).

### Fixed

- **`info`, `verify` and every decode hung on a damaged TrueHD stream** whose
  first restart header states an output time before its first input. The time
  is now placed, and the stream is judged like any other. 0.14.0 hangs on it
  too.
- **`verify --require-profile atsc` no longer refuses a stream of two
  programmes that each have a dependent substream 0.** Each independent
  substream numbers its dependent substreams from 0 (A/52 E.2.3.1.2), and the
  blocks of both were summed ("12 blocks of dependent substream 0"). A
  dependent substream is now of the independent one it follows, and one that
  lacks blocks is named with it where that is not independent substream 0.

## [0.14.0] - 2026-12-12

### Breaking

Changes to the library's public items. The command line is not among them.

- **`oadec_render::BedMode` has a new variant, `Object`, and it is the
  default** (`RenderOptions::default()`): a bed channel rendered as an
  object at its nominal position and trimmed there, where that was measured
  (below). Code outside the workspace that matches on `BedMode` needs an
  arm for it; `BedMode::SpeakerAnchored` is the default of 0.13.0.
- **`oadec_engine::eac3::ReportOptions` takes `require_profile`**, a
  `Profiles` set for `verify --require-profile` (`Profiles::NONE` in
  `ReportOptions::default()`), and **`oadec_engine::api::VerifyOptions` takes
  `require_profile`**, a `Vec<Profile>` (empty by default). Code outside the
  workspace that builds either with every field named must name it.
- **`oadec_eac3::RuleId` has three new variants**, `DiscBdSecondary`,
  `ProfileAtsc` and `ProfileCmaf`, and `RuleId::ALL` is three longer. The
  enum is not `#[non_exhaustive]`: a `match` outside the workspace must take
  the new ones, and code that names the length of `ALL` must change it.
- **`stream::StreamEvent::ConfigChange` has `new_names` and `new_masks`**:
  the names and the WAVE speaker bits of the channels after the change, as
  `Opened` has them, empty where `new` is `None`. Code outside the
  workspace that builds the variant must name them; a pattern without `..`
  must take them.
- **`--bext` reaches the engine through its options**: `output::PcmForm`,
  `decode::Options` and `eac3::DecodeOptions` have `bext`, and
  `stream::StreamEvent::Opened` has `first_sample`, the sample of the stream
  the decode begins at. Code outside the workspace that builds them must
  name the field (`false` keeps the files as they were). `PcmSink` has
  `first_sample`, with a default that does nothing.
- **`decode::WAV_HEADER_LEN`, `decode::WAV_DATA_SIZE_POS` and
  `stream::STREAM_WAVE_HEADER_LEN` hold for files and streams of integers
  without `bext` only**: a file or stream of floats has a `fact` chunk
  (12 bytes, `decode::WAV_FACT_LEN`) before `data`, and `--bext` a `bext`
  chunk (610 bytes) before `fmt `. In a file of floats the bytes at
  `WAV_DATA_SIZE_POS` are the size of `fact`, and 68 bytes into a stream of
  floats is the `fact` chunk, not the samples. Code outside the workspace
  that reads an output by these constants must find `data` by its chunks.
- **`oadec_engine::damf::Options` takes `split`**, for `--on-layout-change
  split` of an object output (`false` in `Options::default()`). Code outside
  the workspace that builds it with every field named must name it.
- **`oadec_truehd::RuleId` has a new variant, `TimingGap`** (the rule
  `timing.gap`, Added), and `RuleId::ALL` is one longer. The enum is not
  `#[non_exhaustive]`: a `match` on it outside the workspace must take the
  new one, and code that names the length of `ALL` must change it.
- **`output::PcmFile` removes the files it made where writing them fails**:
  a `begin`, `write` or `finish` that fails takes back every file of the
  output, finished or not, and every later `write` and `finish` returns an
  error (the new `PcmFile::failed` says so); `nothing` takes them back too,
  and a `PcmFile` dropped with its files open closes them with what they
  hold and removes them only where a close fails. The signatures are
  unchanged; a caller of `api::decode_pcm` with a `PcmFile` of its own no
  longer finds the files of a write that failed. The rustdoc of `PcmFile`
  says when.

### Added

- **`verify --require-profile bd-secondary,atsc,cmaf`** holds an AC-3 or
  E-AC-3 stream to a delivery and fails the run (exit 7) with one finding
  where it does not fit, each an error that only a run that asks for it
  files. `bd-secondary` (`disc.bd_secondary`) is the secondary audio of a
  Blu-ray Disc, Figure 3-5 of the BDA white paper: Dolby Digital Plus to
  256 kbit/s and 5.1, at 48 kHz. `atsc` (`profile.atsc`) is the access unit
  of ATSC A/52:2018 Annex G, 3.3: six blocks of every substream, beginning
  with independent substream 0 of stream type 0, counted from a first frame
  with `convsync` set where a frame has fewer than six; an AC-3 stream is
  not judged by it. `cmaf` (`profile.cmaf`) is a CMAF track of ETSI TS 102
  366 Annex J: those samples, from the first syncframe on, each opening with
  `convsync` set, the parameters Annex F and J.1.5.1 keep constant,
  independent substream 0 and at most dependent substream 0 with the `bsid`
  of J.1.5.2, 48 kHz and 3024 kbit/s at most. A TrueHD stream refuses the
  option (exit 2). Without it nothing `verify` says changes. Being errors,
  the findings fail the run at the default `--fail-on` and below it;
  `--fail-on fatal` passes them (exit 0), as it passes those of
  `--require-disc`, and the help of the three options now says so.
- `oadec rules`, its `--json` and `--markdown`, and
  `docs/conformance-rules.md` list the three new rules.
- **`--bext`**: a `bext` chunk (EBU Tech 3285, version 1) in each WAVE file
  of a decode to samples and of `--render`, between `JUNK` and `fmt `. Its
  time reference is the sample of the stream the file begins at: where
  `--start` began, and where each part of `--on-layout-change split`
  begins; the originator is `oadec`, the description, the date, the time
  and the UMID are empty, so a decode writes the same bytes on every run.
  Refused with any other container and with `-o -` (exit 2). Without the
  option the files are unchanged (`docs/output.md`).
- **`--split-mono` with `--on-layout-change split`**: each part of a
  stream whose layout changes is split by the labels of its own layout, the
  part's name first and the label after it (`film.L.wav`, then
  `film.002.L.wav`, ...; `film.L`, then `film.002.L`, of an output named
  without an extension). In the library, `output::PcmFile` has
  `labels_after_the_name`, which names the files so. The two were refused together, since a layout
  after a change can name its channels otherwise (`docs/output.md`).
- **`decode --format damf|adm --on-layout-change split` of a TrueHD
  stream**: a set for each configuration of the object presentation, named
  as the parts of a sample output are (`OUT.atmos`, `OUT.002.atmos`, ...;
  `OUT.wav`, `OUT.002.wav`, ... for ADM). Each set is what a decode of its
  part alone writes, its events timed from its own start, with a loss report
  of its own under `--loss-report` (`losses.json`, `losses.002.json`, ...),
  but for three cases the documentation names (a later set's first whole
  payload is looked for in its first 64 MiB, counted as memory: the bytes
  of the units held and about 200 bytes for each, so that a stream of very
  small units is held within the bound as well; the first set of a stream
  read as it arrives is held so too). A stretch without the
  presentation ends a set, and the change that brings it back begins the
  next; a change to a programme no set can be laid out by ends the output,
  exit 7, as without the option. A stream read as it arrives splits as a
  file does. A change the decode followed is not a fault by itself. The object
  output of an E-AC-3 programme and `--render` refuse it (exit 2); without
  the option the output ends at the change, as before
  ([`docs/streaming.md`](docs/streaming.md#an-object-output-that-splits)).
  There is no upper limit on the count of sets or parts: a stream that
  changes at every unit makes a set (or a part, and with `--split-mono` a
  file of every channel) of every unit (`docs/streaming.md`, *A layout that
  changes*).
  A failed write of a set takes back every set, the ones closed before too,
  as for the parts of a sample output (`docs/output.md`, *When writing
  fails*), and so does a stream refused at a later set; a file of them that
  cannot be removed is said on standard error either way. The help of
  `--on-layout-change` names the object outputs.
- **Rule `timing.gap`** (warning): a TrueHD timing jump that is not a valid
  seamless branch, at which the input clock reads as moving on by more than
  75 ms and the output clock forward: a gap in the timeline the stream codes
  that no access unit fills, or both clocks gone back together by the rest
  of their 16-bit range, which the stream does not tell apart. The message
  gives both readings (`a gap of N samples (X ms), or the clocks went back M
  samples (Y ms)`); the magnitude is the gap in samples. A valid branch is
  not asked: a stream laid after a part of itself goes back there together,
  and reads as a gap. `timing.invalid_branch` is judged as before
  ([`docs/truehd.md`](docs/truehd.md#seamless-branches)).

### Changed

- **`decode --render` of an E-AC-3 JOC stream to 2.0, 5.1 and 7.1.4 is no
  longer experimental.** Round 11 set it against Dolby's renderer on titles
  held out from the making of the renderer, by rules sealed beforehand: in
  each of the three layouts 16 of 16 windows of 30 seconds passed (the
  worst loudspeaker of a window at 30 dB or more, every other at 35 dB), the
  worst loudspeaker of any window at 38.2 dB. A render of a TrueHD stream
  stays experimental: the reference tool stops early on long streams, and
  too few windows could be measured to judge it. So do the other layouts
  (5.1.2, 5.1.4, 7.1, 7.1.2, 9.1.6, binaural), which the exam did not take.
  What a render writes is unchanged; the help of `--render`, the README and
  `docs/render.md` (*The exam of round 11*) say the split.
- **An object output of a TrueHD stream from a pipe takes less time.** The
  checks of `verify` that run beside the decode of a stream read once
  (`--format damf` and `adm` since round 10, `--render` now) were lent its
  access units one at a time, and the two threads spent more time waking
  each other than checking. They are handed the bytes the decode reads
  instead, in pieces of 256 KiB, and frame them as over a file. The first
  400 MiB of a TrueHD film to DAMF from a pipe took 14% less wall time than
  0.13.0 and 25% less processor time, and up to 9 MiB more memory (31 MiB);
  what is written, said and the exit code are the same.
- **`--render`: a stream's own trims give way to height as Dolby's render
  was measured to.** Away from ear level the surround trim of a stream's
  trim configuration gives way to its height trim linearly in |Z|,
  `surround·min(1, 2Y)·(1 − |Z|) + height·|Z|`, where ETSI TS 103 448
  pseudocode 17 adds the two; at the ceiling the height trim alone. Dolby's
  consumer renderer was measured to do so on 5.1, 7.1, 5.1.2, 7.1.2, 5.1.4
  and 7.1.4, within 0.006 dB at 76 points each, against a rule sealed
  before the measurement (`docs/render.md`, *Trims*). What changes: the
  render (every layout, 2.0 and binaural) of a stream whose trim element
  gives the layout's configuration trims of its own (`global_trim_mode` 2),
  for objects above or below ear level and behind the front wall. A stream
  with the automatic trim, or none, renders as before, and so does every
  decode without `--render`.
- **`--render`: bed channels are rendered as objects at their positions
  and trimmed there**, as Dolby's consumer renderer was measured to do on
  2.0, 5.1, 7.1, 5.1.2, 7.1.2, 5.1.4 and 7.1.4 (every share within
  0.006 dB, against a rule sealed before the measurement), where ETSI TS
  103 448 routes them by its table 6 and leaves them untrimmed. On 5.1 and
  2.0 they take the 5.1 of room balance whatever the stream's warp mode,
  but under the Pro Logic IIx downmix (the downmix the render uses, so
  `--warp-mode` decides), whose beds were not measured and keep table 6
  there. The beds measured were E-AC-3 JOC; the rule applies to TrueHD
  beds by inference (the renderer is codec-independent after OAMD), not
  measured. A stream's own trims were measured on beds in configuration 1
  (5.1 and 2.0); on 7.1 to 7.1.4 and binaural they reach the beds as they
  reach objects, inferred from the object measurement, not measured on
  beds.
  It holds for L, R, C, Ls, Rs, Lb, Rb, Tfl, Tfr, Tbl and Tbr on those
  layouts (and binaural); Tsl, Tsr, Lw, Rw and every channel on 9.1.6 were
  not measured and keep the old path, and the LFE goes to the LFE
  (`docs/render.md`, *Bed channels*). What changes: the render of a stream
  with a bed channel other than the LFE, on every layout but 7.1.4 (where
  each of those channels still plays whole on its own loudspeaker, unless
  the stream gives configuration 8 trims of its own, inferred as above)
  and 9.1.6. In the
  library the new `BedMode::Object` is the default and
  `BedMode::SpeakerAnchored` is the old reading, kept for measurement;
  `direct::measured_as_object` and `direct::object_gains` are new.
- **A render to a layout that is not downmixed asks for no warp mode.**
  `--render 7.1.4`, `9.1.6` and the other layouts rendered as they are,
  `binaural` among them, have no use for a warp mode, and the decode under
  them no longer asks for the stream's: it does not read ahead for the first
  whole Object Audio Metadata payload, nor count the stream's mode only to
  forget it. In the library, `damf::Options` with such a `render` and
  `warp: None` no longer reads as `Warp::Stream`, and the new
  `render::RenderTo::follows_warp` says which renders follow a mode (5.1
  and 2.0). The renders of 5.1 and 2.0 still follow the stream's mode by
  default, and `--warp-mode` is refused with the other layouts as before.
  What a render writes and says is the same.
- **`decode --render -` reads standard input once, as it arrives**, as
  `--format damf` and `adm` have since round 10, and no longer takes it into
  memory whole: a TrueHD film of 2.6 GB rendered to 7.1.4 from a pipe took
  28 MiB where it took 2 524 MiB, and the file written is the bytes
  of the render of the file. A render to 5.1 or 2.0 looks for the stream's
  warp mode in the first 64 MiB of a stream read once, as an object output
  does (`docs/streaming.md`, *A render from standard input*). Read once, a
  render of the first 400 MiB of a TrueHD film from a pipe took the wall
  time of 0.13.0's (0.95 to 1.00 of it, the median of ten to sixteen pairs
  of runs in each layout) and about 4% more processor time: the checks of
  `verify` run beside the decode, as they do for an object output read once.
- **A decode of an AC-3 or E-AC-3 stream to headerless samples (`--format
  pcm`) no longer warns of the channel mask.** Such a file has no mask; the
  warning that a WAVE output gives a channel without a bit ("writing an
  unassigned mask") said nothing true of it. A TrueHD decode never gave it.
  Only standard error changes, and only for a programme with a channel WAVE
  has no bit for; the samples and the exit code are the same.
- **A WAVE or Wave64 file of floats has a `fact` chunk** between `fmt ` and
  `data`, as the WAVE format asks of every format that is not integer PCM:
  the samples of each channel, written with the sizes. This changes the
  default output of every E-AC-3 decode and every render to `wav` (12 bytes
  more before the samples) and of every float `w64` (32 bytes more); the
  samples are the same bytes. A file that becomes RF64 says `0xFFFFFFFF`
  there and counts in `ds64`; a WAVE stream to standard output says
  `0xFFFFFFFF` too (its header is 80 bytes for floats). Files of integers
  are unchanged (`docs/output.md`).
- **A write that fails takes back every file of what it ends** (exit 2, as
  before): the making of a file, a write or the closing of one, in every
  container, with `--split-mono` and `--on-layout-change split`, for DAMF,
  ADM and `--render`. The paths used to differ: a split output that could
  not make a file took back the others, a refused stream its files, and
  every other failure left what it had written, a file whose header said
  what was handed over or nothing at all. Where `-p all` fails, every
  presentation goes, from a file or a pipe; read as it arrives (`-p all`
  with `--json` or `--report`, and `--programme all`), a member that fails
  is a decode of its own, and only its files go. A file the run did not make is
  not touched (a DAMF set whose second file cannot be made used to leave
  the first). A decode that fails on its stream keeps what it decoded, as
  before; where closing a file of it then fails, that is a failed write,
  and every part and presentation goes. A file that cannot be removed is
  said on standard error (`warning: <file> could not be taken back after
  the failed write: <reason>`), the exit code unchanged. The rule and why:
  `docs/output.md`, *When writing fails*.
- The reports of `verify` and of a decode name `timing.gap` where a stream
  has such a jump: a warning line, and the rule in `--json`. Exit codes do not
  change under any `--fail-on`: the jump it is named at is an invalid branch,
  an error already. None of the 127 reference streams has one.

### Fixed

- **An empty standard input to `--render`, `--format damf` or `adm` says
  `no access units found`** (exit 2), as a render of 0.13.0 did, where it
  said `the stream can be read once, as it arrives, and it already was`;
  0.13.0 said that of an object output too. A stream read as it arrives
  that ends within its first 64 KiB is all head, and every reader of it
  ends where it ends.
- **A DAMF set or an ADM file that cannot be made names the file** in the
  error (`creating <file>: <reason>`), where the run said the system's
  reason alone and no file. The exit code is 2, as before.
- **A write or a close that fails once a file is made names the file** in
  the error (`writing <file>: <reason>`), in every container, with
  `--split-mono` (the file of the channel that failed) and for DAMF, ADM and
  `--render`, where the run said the system's reason alone. The exit code
  is 2, as before.
- **The rate `verify --require-disc bd` judges an E-AC-3 stream by is that
  of TS 102 366 F.6.2.2**: the rate of each syncframe from its own block
  count, summed over a frame. It took the bytes of a frame over the blocks
  of the syncframe that opens it, and so put a stream whose substreams have
  different block counts above its rate: 100 bytes of independent substream
  0 in one block beside 200 of independent substream 1 in six read 450
  kbit/s, where they are 200. A stream whose syncframes
  have one block count reads what it did; none of the corpus changes.
- The pass ahead of a TrueHD object output, which past its first 1200
  access units only parses while it looks for the first whole Object Audio
  Metadata payload, now ends that look where the channels of the
  presentation change under one configuration (their count at a restart
  header, their assignment at a major sync), as the decode does. Before, it
  read on and could take the warp mode and trim configurations of the output
  from a payload of the part after the change, which the output never
  reaches.

## [0.13.0] - 2026-12-08

### Breaking

Changes to the library's public items. The command line is not among them:
what its default outputs change is under Changed, and what was wrong in its
reports under Fixed.

- **`oadec_engine::eac3::ReportOptions` takes `require_bd`**, for `verify
  --require-disc bd` of an AC-3 or E-AC-3 stream (`false` in
  `ReportOptions::default()`). Code outside the workspace that builds it with
  every field named must name it.
- `oadec_engine::api::BUFFER_AND_DISC_ARE_TRUEHD` is
  `BUFFER_IS_TRUEHD`, for `--trace-fifo`, and `DISC_OF_AC3_IS_BD`, for a
  disc of `--require-disc` other than `bd`.
- **`oadec_engine::damf::Options` takes `render`**, `None` for the object
  output (`--render`; `None` in `Options::default()`). Code that builds it
  with every field named must name it.
- **New variants of public enums**: `damf::Warp::None` and
  `damf::TrimMode::None` (`--warp-mode none`, `--trim-mode none`), and
  `JocCompat::DolbyUnmuted` (`--joc-compat dolby-unmuted`). A `match` on
  them outside the workspace must take the new one.
- **The outputs of a decode to samples** (`--format caf|w64`,
  `--sample-format`, `--split-mono`; Added): `decode::Format` has `Caf` and
  `W64`, and `decode::WavSample` has `Int32`, which a `match` outside the
  workspace must take; `decode::Options` and `eac3::DecodeOptions` take
  `sample_format` and `split_mono` (`None` and `false` for what they wrote
  before); `decode::run_every` takes an `output::PcmForm` where it took a
  `Format`; `stream::StreamEvent::Opened` has the `names` and the `masks`
  of the channels; `decode::Frame` has their `labels`; and
  `decode::PcmSink` has a provided `channel_names`, which a sink that
  writes one file of every channel need not write, and a provided `splits`
  (`false`), which such a sink says `true` to, to be warned of its files;
  `stream::StreamOptions` takes `split` (`false` in `StreamOptions::new`),
  which code that builds it with every field named must name. `PcmFile` is
  now `output::PcmFile`, still at `decode::PcmFile` and `api::PcmFile`.
- **`oadec_engine::source::Reader` has `Once`**, the reader of a stream read
  once, as it arrives (`Source::once`, `Source::stdin_once`), which a
  `match` outside the workspace must take.
- **What an E-AC-3 frame breaks is in its parse** (the constraints of TS 102
  366 that `verify` checks; Added): `oadec_eac3::Frame`, `frame::Partial`
  and `Decoded` have `breaches`, and `Bsi` has `dialnorm_bits`. Code outside
  the workspace that builds one with every field named must name them.

### Added

- **`decode --format caf` and `--format w64`**: the samples in a Core Audio
  Format file (`desc`, a `chan` chunk with the channel mask of the WAVE file
  as its bitmap, 64-bit sizes) or a Sony Wave64 file (WAVE's extensible
  `fmt ` under GUIDs, 64-bit sizes), each holding exactly the samples of
  `--format pcm`, for programs that read no RF64 and files past 4 GiB that
  are to stay one file. To a file only: `-o -` with either is refused. The
  CAF file is written by the writer of the DAMF set's audio, whose own file
  is unchanged ([`docs/output.md`](docs/output.md)).
- **`decode --sample-format s24|s32|f32`**: the sample format written,
  instead of the decode's own (24-bit integers of TrueHD, 32-bit floats of
  AC-3, E-AC-3 and `--render`), in every container, to a file and to
  standard output. Integers widen exactly (`s24` to `s32` by eight bits,
  to `f32` divided by 2^23); floats become integers scaled by 2^(bits-1),
  rounded to the nearest with ties to even, and clipped at full scale. A
  clip is never silent: the run says on stderr how many samples were
  clipped, the peak and the gain that would have avoided it, applied as a
  32-bit factor or in double precision, and the JSON report has them in
  `clipped` (the peak `null` where it is 0, the gain `null` where nothing
  was clipped); the exit code is not changed. A render to integers is the
  float render by this rule.
- **`decode --split-mono`**: a mono file of each channel, named by the label
  the run prints before the extension (`film.L.wav`, `film.obj3.wav`,
  `film.Ltf.wav`), each with the channel's own speaker bit in its mask, also
  where the file of every channel can state none (a render to 7.1.2 or
  9.1.6), written as the samples are decoded. The run warns of the files
  that carry no bit, by their channels (`... writing an unassigned mask in
  their files`), and of none where every file has its bit; without
  `--split-mono` the warnings are what they were. It applies to every
  container, sample format and path of a decode to samples, `-p all`,
  `--programme all` and `--render` among them; `-o -`, the object outputs
  and `--on-layout-change split` refuse it ([`docs/output.md`](docs/output.md)).

- **`verify` of an AC-3 or E-AC-3 stream names what a frame breaks of the
  constraints TS 102 366 puts on an encoder**, each under a rule of its own
  with the frame and the substream it is in: an exponent strategy or a
  parameter of reuse where there is nothing to reuse
  (`audblk.exponent_reuse`, `audblk.parameter_reuse`), a reuse after the
  dimensions changed (`audblk.reuse_after_change`), coupling with fewer than
  two channels (`audblk.coupling_channels`), spectral extension without a
  region to copy or to fill (`audblk.spx_region`), a delta bit allocation
  code of 3 or segments past the fifty bands (`audblk.delta_reserved`,
  `audblk.delta_range`), a `dialnorm` of 0 (`bsi.dialnorm_reserved`), the
  five eighths of an AC-3 frame (`frame.five_eighths`), substreams out of
  their order or of another shape (`substream.order`,
  `substream.alignment`), and an object payload twice in a frame
  (`emdf.payload_frequency`). All are warnings, and an enable flag set for a
  tool the frame does not use (`audfrm.unused_flag`) is information: none
  changes an exit code by default. A census of 1226 AC-3 and E-AC-3
  tracks found three frames that break one, all of `frame.five_eighths` and
  written so by their encoders (`docs/eac3.md`).
- **`verify --require-disc bd` takes an AC-3 or E-AC-3 stream**, and holds
  it to the bounds Figure 3-4 of the BDA white paper puts on a primary audio
  stream: Dolby Digital to 640 kbit/s and 5.1, Dolby Digital Plus to 4.736
  Mbit/s and 7.1, at 48 kHz (`disc.bd_primary`, an error). `hddvd` and
  `dvda` are still refused for the family.
- **`oadec au` prints a frame of an AC-3 or E-AC-3 stream**: every syncframe
  of the frame with its header, `bsi`, blocks, coding tools and what it
  breaks, in text or `--json`.
- **`decode --joc-compat dolby-unmuted`, an option.** The first frame and a
  gap of the JOC sequence counter as `dolby` decodes them, a splice as
  `standard` does: the history forgotten and the frame ramped from zero, with
  none of the 20 ms of silence `dolby` leaves there as Dolby's decoder does.
  Where nothing is spliced its objects are those of `dolby` to the byte. It
  says so on stderr, names its rules in the loss report's `policy`, and says
  that it changes nothing where it has nothing to act on. It is not the
  default (`dolby` is, below; `docs/joc.md`). A second sealed exam of the first-frame rule
  on 22 held-out broadcast titles found it supported: all 153 scorable
  objects of 19 groups within the sealed limit under `dolby` and
  `dolby-unmuted` alike, none under `standard`; no cut held a splice, so the
  exam does not tell the two Dolby modes apart
  (`docs/audit/evidence/round-10-2026-12/i6-first-frame-exam.json`).
- **`tools/joc_bands.py --format-floor`** gives, beside every ratio, the one
  Dolby's own object decode has against itself rounded to 24 bits. With it
  the distance of the JOC objects from Dolby's at 12 and 18 kHz (74.1 and
  61.4 dB at the median over a library) is read for what it is: the 24-bit
  rounding of the DAMF output against Dolby's 32-bit float, not a difference
  of the decoders. Over 27 cuts the objects stand at that ceiling to 0.23 dB,
  and before the rounding 124 to 136 dB from Dolby's, with a white remainder
  at the floor of 32-bit float arithmetic in every band. Nothing of the
  decode changes (`docs/joc.md`,
  `docs/audit/evidence/round-10-2026-12/i6-high-bands.json`).
- **`decode --render LAYOUT`, experimental**: the object programme of a
  TrueHD Atmos or E-AC-3 JOC stream rendered to 2.0, 5.1, 5.1.2, 5.1.4, 7.1,
  7.1.2, 7.1.4 or 9.1.6 as it is decoded, in memory and a block at a time, to
  a 32-bit float WAVE file (or raw samples with `--format pcm`) in the
  layout's channel order with its WAVE channel mask. A stream without an
  object programme is refused. What was measured against Dolby's renderer,
  and where the render is only approximate, is in `docs/render.md`. A decode
  without `--render` writes what it wrote before, to the byte.
  The objects of an E-AC-3 stream follow `--joc-compat` as in a decode to
  objects: `dolby` by default, and only a mode given is said.
  `--warp-mode none` is refused, as is any `--warp-mode` of a layout other
  than 5.1 and 2.0.
  A render to 5.1 or 2.0 says under `render:` which of the trim
  configurations the stream declares the layout does not apply; the DAMF
  default that keeps them in the header is not a render's.
- **`decode --render binaural --hrir SET.wav`, experimental**: the object
  programme rendered for headphones. The renderer feeds a virtual 7.1.4 at
  the directions of ITU-R BS.2051-3 (the top loudspeakers 30 degrees up),
  and each loudspeaker is folded to the two ears through the head-related
  impulse responses of the nearest measured direction of the set, by a
  partitioned convolution in the frequency domain; the run says the
  direction each loudspeaker took and how far off it is, and the peak. The
  LFE reaches both ears through no response at +5.5 dB, the level of the
  Dolby Atmos Renderer user's guide (`--binaural-lfe` gives another, or
  `off`). Nothing is limited, resampled or interpolated, and there are no
  distance modes and no room. oadec carries no set: `tools/sofa_to_hrir.py`
  turns a SOFA file (for example SADIE II, Apache-2.0) into oadec's own two
  files, a float WAVE file of the responses and a JSON file of their
  directions (`docs/render.md`).
- **`oadec-render`, the experimental object renderer crate** behind it: beds
  and point objects with the Cartesian point source panner of ITU-R
  BS.2127-1 (the panner of ETSI TS 103 448 clause 5.2.2) over the panner
  targets of TS 103 448 annex A, bed channels by its table 6 (and on 9.1.6,
  which its tables do not have, by the DirectSpeakers rules of BS.2127-1
  with the positions of ETSI TS 103 420 annex B), object gain, and ramps as
  linear gain interpolation. Objects are trimmed as TS 103 448 clause 5.3
  says, bed channels are not: the automatic trim, or the trims the stream
  carries, which take effect for every object at the start of the payload
  that carries them; 7.1.4 and 9.1.6 have no automatic trim but take the
  stream's trims of their configuration. 5.1 and 2.0 follow the
  Dolby Atmos Renderer user's guide: the 5.1 downmix a programme's warp mode
  names (direct render, room balance with the warp of ETSI TS 103 420 table
  32, Lo/Ro or Pro Logic IIx from 7.1), and 2.0 as the Lo/Ro of that 5.1,
  trimmed as the 5.1; panning to 5.1 and 2.0 directly is kept as an
  experimental option. Size, zones, snap, divergence and screen are not
  rendered.
- **`decode --format damf --trim-mode stream` keeps a TrueHD stream's trim
  configurations**, those of its first whole payload, as it keeps an E-AC-3
  stream's; `stream` is the default of every codec since this release
  (under Changed). A master with three configurations, encoded by Dolby's
  TrueHD encoder, decoded and encoded again, gave the same configurations in
  all 63 payloads (`docs/oamd.md`). A TrueHD stream without a trim element
  is written as before.

### Changed

- `oadec au` of an AC-3 or E-AC-3 file prints its frame where it said the
  file held no access unit.
- A render whose file cannot be made says `creating <path>: <error>`, as a
  decode to samples does, where it said `<path>: <error>`: the two write
  through one writer. The exit code is the same.
- **Faster decoding, the same output to the bit.** TrueHD reads its Huffman
  codes through a 64-bit buffer, runs the prediction filters of a block one
  sample across every channel at a time and the rematrixing of the
  substream that carries the objects two samples at a time, and packs 24-bit samples into a buffer sized
  once. A DAMF or ADM output is written on a thread of its own, 32 access
  units or 8 frames behind the decode; what the decode says is still said in
  the order it was said, and the first failed write still ends the run. A JOC
  decode with four objects or more makes half of their synthesis on a second
  thread. Where a block's filters leave the range of the stream, the block is
  filtered again channel by channel, as before. `tools/bench.py --compare`
  runs one untimed warm-up and changes the order of the binaries every run;
  `tools/mutants.py` takes `--release` and `--timeout` for a busy machine.
- **Default output change: object outputs keep the warp mode and the trim
  configurations the stream declares.** Without `--warp-mode`, the DAMF
  header's `warpMode` and the ADM BWF file's `dbmd` warp byte are the mode
  the stream declares; without `--trim-mode`, the DAMF header writes the
  configurations it declares as a `trimMode` block. Both come from the first
  payload of an E-AC-3 stream and the first whole payload of a TrueHD one,
  and both were opt-in (`stream`) since round 8: an output that named no
  mode was encoded as warping, which most E-AC-3 streams do not declare (the
  library census of round 10: 38 of 52 tracks lost their mode, 5 their
  configurations), and the loss ledger counted `warp-mode-dropped` and
  `trim-config-dropped`. No TrueHD stream of the library has a trim element,
  which carries both, so none of their outputs changes. The new value `none`
  of either option writes what 0.12.0 wrote: `--warp-mode none --trim-mode
  none` gives its outputs byte for byte. Only the header and, in `dbmd`
  segment 9, the warp byte and the segment's checksum change; the metadata
  and the audio do not. A stream that declares warping now names it, which
  encoders assumed before; one that declares no mode and no configurations
  is written as before, and nothing is said of it unless `stream` is asked
  for (`docs/oamd.md`). The library does the same: `damf::Options` with no
  `warp` or `trim_mode`, as `Options::default()` builds it, writes the
  stream's; `Warp::None` and `TrimMode::None` give 0.12.0's output.
- **`decode --format damf|adm` reads standard input once, as it arrives.** It
  took the whole stream into memory first: a TrueHD film of 2.6 GB to DAMF
  peaked at 12.8 MiB, against 2 527 MiB. A TrueHD stream's checks of
  `verify` run on a thread of their own over the units of the same pass; the
  files, the loss report, what is said and the exit code are those of the
  decode of the file. A TrueHD stream holds the units it reads ahead for its
  first payloads and decodes them after it, under every option: its first
  second, for the payload whose columns are judged, and under `--warp-mode
  stream` or `--trim-mode stream`, the defaults, at most its first 64 MiB
  while it looks for its first whole payload. A file is decoded as before. An ADM BWF file still cannot go
  to standard output: Dolby's tools refuse the only form a one-pass writer can
  make (`docs/streaming.md`).
- **`decode --joc-compat` defaults to `dolby`; a change of the default
  output.** The objects of an E-AC-3 JOC stream (`--format damf` or `adm`)
  start, and resume after a splice or a gap of the JOC sequence counter, as
  Dolby's object decoder makes them: the first frame from its own matrix, a
  splice muted, a gap ramped from zero. Each rule met Dolby's decoder on
  material it was not fitted to: the first frame in two sealed exams on
  held-out titles (153 of 153 objects in the second), splices and gaps in
  round 8 (14 of 14, 9 of 9). Only the object audio of the first frame and
  of the frames around a splice or a gap changes, and the loss report gains
  `policy`; the metadata, the core and every decode to samples are as they
  were. The default says nothing of itself on stderr, and a TrueHD stream or
  a decode to samples says nothing of it either. **The decode of 0.12.0 is
  `--joc-compat standard`**, which stays: it is TS 103 420 clause 6.6.5 as
  printed (`docs/joc.md`).
- **Library: `JocCompat::default()` is `Dolby`, and `api::decode_objects`
  decodes as `dolby`; a change of the API's behaviour.** The library's
  default is the command line's: `api::decode_objects`,
  `calls::decode_objects`, `eac3_objects::run` and `eac3_objects::write`
  decode the objects of an E-AC-3 JOC stream as `--joc-compat dolby` does,
  loss report included, and say nothing of the mode in their remarks. **The
  decode of 0.12.0 is `api::decode_objects_with(…, JocCompat::Standard, …)`**
  (or `eac3_objects::write_with`). `TapOptions::default()`, the measuring
  tap's, keeps the standard's rules.
- **The object metadata of an E-AC-3 JOC stream is timed 256 samples later
  in DAMF and ADM.** An event is `smploffst` samples past the first sample of
  its syncframe (TS 102 366 clause H.2.2.3.2; TS 103 420 clause 5.3.2 adds
  1 536 per frame and nothing for the decoder); the decode took the 256
  samples of the decoder delay off it as well as off the audio, so every
  event came 256 samples early. One encoder's TrueHD and JOC encodes of the
  same programme now say the same sample for the same update (284 of 284
  events over 28 scenes were 256 apart before), and the objects' audio of the
  two decodes is aligned at lag 0. The audio, PCM output, TrueHD and what
  `info` and `verify` report do not change (`docs/joc.md`).

- **A TrueHD stream whose first Object Audio Metadata places its elements
  in other columns than its major sync is refused by `--format damf` and
  `adm` (exit 2)**, and the run names the first column at which the two
  part. Where the first payload comes in the first second of the stream,
  the refusal comes before anything is written, and the pass ahead ends
  there, without looking on for a whole payload; where it comes later, which
  the pass that reads it ahead does not reach, the refusal comes where the
  decode meets it, and the files begun are removed (a render's as well,
  every mono file of `--split-mono` among them). Up to 0.12.0 it was
  written with a warning,
  the audio in the columns of the major sync and the metadata by the ids of
  the payload, so the metadata of an element went with the audio of
  another (a major sync that says no LFE over a payload with an LFE before
  its objects put the first object's metadata on the LFE's audio). This is
  a change of the default output, and only of such streams: none of the 127
  streams of the measurement corpus, and no log of a library run, shows
  the warning. Where the payload agrees with the major sync column for
  column and has more elements after them, the events of those elements,
  which have no column of audio, are left out of DAMF and ADM, counted, and
  the run says how many and of which ids; DAMF wrote them before, for an id
  its header does not have, and ADM dropped them without a word. The
  `metadata:` line of DAMF, ADM and a render counts the events that reach
  an element, those left out apart. The exit code does not change. Every
  other stream, the 127 among them, is written to the byte as before. A
  stream read from standard input is refused as a file of it is: the units
  the pass ahead reads are held and decoded after it (`docs/oamd.md`).

### Fixed

- **`--joc-compat` with nothing to act on names `--render` among what it acts
  on.** The line `joc compat: dolby changes nothing here` (and that of
  `dolby-unmuted`) said the mode applies with `--format damf or adm`; it
  applies with `--render` too, as the help says.
- **TrueHD: a major sync that declares another object programme starts the
  payload checks again.** Two object encodes of one layout laid end to end
  made every payload after the join an `evo.oamd_unusable` error and an
  `evo.program_mismatch` warning, and a decode with
  `--on-layout-change split` exited 7 on them (`docs/truehd.md`).
- **TrueHD `verify`: the major sync that brings the first configuration back
  is named for what it changes.** One that changed the rate alone was not
  named; one that brought substreams back was named for a presentation's
  channels. The count of every other stream is unchanged.
- **TrueHD `verify`: a timing jump whose input interval comes to 0 says
  which branch conditions hold.** Each of the four conditions was reported
  failed there, the advance within 75 ms among them; each is now judged on
  its own (the `timing.invalid_branch` message and the four fields of a
  branch in `--json`). An interval of 0 fails the data rate, so the branch
  is invalid as before and no verdict changes.
- **`--decorrelate` with `--ecpl-spec`: a frame held back for enhanced
  coupling keeps the decorrelation it was given under.** A change of scope
  while the decoder held a frame, as when a dependent substream appears,
  was taken by the held frame too, which was then left plain and counted as
  such. The default decode is unchanged.
- **`tools/mutants.py` runs nothing when it is imported.** The run, and the
  change of directory before it, are in `main()`, which only running the
  file calls; importing the module to read its lists started a run of the
  suite. Its options and output are unchanged.
- **serde_json 1.0.157**, which fixes RUSTSEC-2026-0649 and RUSTSEC-2026-0650
  in its parser; the three lock files took 1.0.154. Its serializer is
  unchanged: over the 127 streams of the corpus the binary before and the
  binary after give the same exit codes, reports and bytes.

### Documentation

- `--decorrelate`: what was measured of where it differs from Dolby's
  decoder. The order of transient pre-noise processing and the
  decorrelation was measured against Dolby's on two 3/2 streams and is
  kept; the 33 dB of the stream with bursts lies in the first four blocks
  after a burst; two 7.1 streams coupled in both substreams, made for the
  check, stand at 83 to 92 dB in the front pair and 45 to 51 dB in the side
  and rear pairs; a concealed frame and a frame of fewer than six blocks are
  still not measured (`docs/eac3.md`). Forty groups of one of them are a new
  test fixture, `eac3-71-coupled.ec3`.

- What differs from truehdd 0.7.1 by choice: a copy presentation decoded by
  itself, the text of a DAMF `pos`, `scBedConfiguration`, an object output
  of a stream without an object presentation, no rule on the DRC fields, a
  presentation the first major sync does not carry, and `info` of a stream
  whose configuration changes.
- Seamless branches (`docs/truehd.md`): every access unit decodes to its
  frame at a jump, as the Dolby Reference Player gives it; truehdd 0.7.1
  leaves out the branch unit at 84 of 108 valid branches whose output time
  jumps, over eight library tracks. Where the Reference Player's length
  differs (`docs/dolby-tools.md`): it gives the `zero_samples` padding of the
  last access unit, and leaves out two units at a jump that is not a branch.
- **`docs/output.md`** lists every output of a decode to samples: the four
  containers and what each states, the sample formats and the rule between
  them, how the mono files are named and masked, and which programs were
  measured to read each. `docs/render.md` gives the masks of a render in
  CAF, Wave64 and mono files; they were checked against the WAVE speaker
  bits, and none of the masks the render writes was wrong.
- **What a stream on standard input costs each command**: `decode --render`
  takes it into memory whole, as `compare` does, which the README and
  `docs/streaming.md` did not say; the README still had `decode --format
  damf` and `adm` holding it, which read it once since round 10. Where a
  stream read once and a file of it can part (no whole payload in the first
  64 MiB), `docs/streaming.md` says what parts: the header's warp mode and
  trim configurations and the loss counts of the two, not the audio, the
  events or the exit code.

## [0.12.0] - 2026-12-05

### Fixed

- **E-AC-3 2/0: rematrixing is undone before spectral extension**, and only up
  to the narrower of the two channels. The extended band of a stereo stream
  with both tools was too quiet, on the right channel by 1,3 to 6,1 dB on the
  streams the order was found on and by 6,5 to 24,3 dB on three streams
  encoded afterwards (`docs/eac3.md`).
- **`decode -p all` without a report refuses the options of a JOC object decode**
  (`--joc-lag`, `--no-clip-gain` and the like), as it does with one. It took
  them and did nothing with them.

### Changed

- **E-AC-3: the noise of spectral extension is the one Dolby's decoder was
  measured to draw**, from the dither state of the channel. `--no-dither` does
  not turn it off, as before (`docs/eac3.md`).
- **AC-3 and E-AC-3: coefficients are rounded as Dolby's decoder was measured to
  round them**, which takes a channel without other differences from 85 to 106
  dB against its decode to 139 dB (`docs/eac3.md`).
- **`decode --decorrelate` (experimental, off by default) follows a rule
  measured on Dolby's decoder** in place of the weight fitted here before: a
  correlation under the coupling, a gate, a drawn term, a limiter and a
  transient control. The coupling channel coded with the hybrid transform is
  decorrelated too (`NotApplied::Aht` is gone; give `--aht-coupling-fill dolby`
  with it), and so is a 7.1 programme, its core and its dependent substream of
  the side and rear pairs (`ProgrammeScope::SevenOne`). On eleven held-out
  streams the coupled range stands at 33 to 102 dB against Dolby's decode, where
  a decode without it stands at -0,2 to 7,0. `ProgramDecoder::settle` takes the
  bytes of the next frame with its header. With the option off nothing changes
  (`docs/eac3.md`).

## [0.11.0] - 2026-12-04

### Added

- **`decode --joc-compat standard|dolby`** for the objects of an E-AC-3
  stream with JOC (`--format damf|adm`). `standard`, the default, is the
  decode as it was. `dolby` follows Dolby Reference Player 4.3 where it was
  measured to differ from the standard: the first frame, a splice and a gap
  of the JOC sequence counter, and every frame of a run of zeros of the
  counter muted (`docs/joc.md`, which says which rule was measured, matched
  or not measured). It says so in one line on stderr, the loss report of
  such a decode names the policy (`policy`, optional in
  `docs/schemas/loss-report.schema.json`), and where it has nothing to act
  on it says that and changes nothing. The library takes the mode through
  `api::decode_objects_with`; `decode_objects` is unchanged.
  `tools/joc_discontinuity.py` rebuilds the objects around a discontinuity
  under each candidate rule, from a `joc_tap` dump, and refuses a case it
  does not model.
- **`decode --aht-coupling-fill none|dolby`, off by default.** `dolby` gives
  the coefficients without bits of a coupling channel coded with the hybrid
  transform the dither Dolby's decoder was measured to give them
  (`docs/eac3.md`). It stays an option: on the streams it was measured on it
  brought the centre's coupled band 28,72 to 58,94 dB closer to Dolby's
  decode, but the row was rejected under the thresholds written down before
  it was run (one stream short of the whole-band bound, one tone short of
  the gain asked), and the second row could not be measured. Where it has
  nothing to act on (TrueHD, a decode without dither) it says so on stderr
  and changes nothing. `tools/aht_cpl_fill.py` states the rule again and
  compares decodes with it and without it.
- **`decode --format damf --trim-mode stream`, an option.** The `.atmos`
  header takes the trim configurations a stream declares (`trimMode`): every
  field Dolby's encoders were measured to read back (centre, surround and
  height trims, the two balances), a disabled configuration as
  `autoTrim: false`, and `global_trim_mode` 1 as nine of those; the loss
  ledger then counts as dropped only what the header does not carry. It is
  refused with `--format adm` before anything is made, and with a sample
  output. A TrueHD object output keeps no trim configurations and says so.
- **`oamd --dump` and `emdf --dump` label an object of an intermediate
  spatial format `isf`**, where they said `bed`.
- **Round 8 measurement rows** in `tools/measure/` (the M9 preregistration
  and the rows after it), and truehdd 5923aaf as a version family. The
  results, the rows that did not hold among them, are in
  `docs/audit/evidence/round-8-2026-12/`.
- **`verify` names what an EMDF container carries that the clause does not
  allow.** Six rules for the AC-3 family and one for TrueHD:
  `emdf.duration_groups` (warning), `emdf.reserved_bit`,
  `emdf.container_padding`, `emdf.payload_unknown` and
  `emdf.payload_unparsed` (information), and `emdf.protection_truncated` and
  `evo.protection_truncated` (errors) for a container whose data ends inside
  its protection block with every payload before it whole. Such a container
  was counted as a missing one before; its payloads are still not used and
  the exit code is the same. In a stream that never shows it carries EMDF
  such a read is the false sync word it was (`docs/conformance-rules.md`).
- **`verify` names what an Object Audio Metadata payload carries that nothing
  reads**, in both families, as warnings: `*.oamd_unknown_element`,
  `*.oamd_unread_element` and `*.oamd_padding`.
- **Every JSON report says the protection words were not checked**:
  `protection.verification` is `"not_attempted"`, always. oadec has no key.
- **The oracle lock of `tools/measure/` records each tool's Authenticode
  signature.** A Dolby tool whose signature is not valid cannot be locked,
  a manifest that names one is refused, and a verdict of `reproduced` cannot
  be given across two version families. The measurements of round 7 against
  Dolby Reference Player 4.3 and Dolby Media Encoder 4.0 are in
  `docs/audit/evidence/round-7-2026-11/`; what could not be measured, and
  every hypothesis that did not hold as it was written down, is recorded as
  that.

### Changed

- **A DAMF bed with front heights is written in the order Dolby's encoder
  takes.** The default (conformed) DAMF set writes its bed in the order
  L R C LFE Lss Rss Lrs Rrs Lfh Rfh Lts Rts Lrh Rrh Lw Rw, LFE2 last; before,
  the ten of 7.1.2 came first and Lfh/Rfh after Lts/Rts, an order Dolby
  Encoding Engine 6.5.4 refused ("Bed channels not in SMPTE/ITU order").
  Only a conformed bed with Lfh and Rfh changes, in the header's bed lists
  and the order of the audio's columns; channel ids, metadata, the loss
  report and the exit code are unchanged, and a bed of 7.1.2 or less is
  written as it was. Where LFE2 goes was not measured (`docs/oamd.md`).
- **`decode --decorrelate`: the left surround takes the minus and the right
  the plus**, the other way round from before, as Dolby's 5.1 decodes were
  measured to have them. A decode without the option is unchanged.
- **TrueHD: a change of a presentation's channels under one configuration is
  met.** A restart header whose channel count differs from the one before,
  or a major sync whose channel assignment of the six- or eight-channel
  presentation (or of the sixteen channels of the object presentation)
  differs, is a change of configuration: by default the decode stops there
  with exit 7, `--on-layout-change split` begins a new part, and `verify`
  names it (`config.changed`). Before, such units were written under the old
  header and labels. `decode -p all` stops only the presentation that
  changed.
- **TrueHD: a repeated access unit is judged for the whole unit**, so every
  presentation drops or keeps the same unit, and a unit whose timing and
  samples repeat but whose bytes differ is kept.
- **TrueHD: the lossless check is not held against a section a branch
  covers**, valid or not; it is counted as skipped.
- **What a pass keeps is bounded.** The timing model of a TrueHD stream keeps
  the first 64 branches and counts the rest; an E-AC-3 pass keeps the first
  frames without a container and held cuts up to the listing limit and
  counts the rest. The counts and the findings listed are what they were; an
  invalid branch past the 64th is now named in `first_error`.
- **TrueHD `--warp-mode stream` reads the warp mode of the first whole
  payload** (`warpMode` in a DAMF header, `dbmd` in ADM), where it wrote
  the default and said the stream declares none.
- **A field added to public option structs**: `ProgramConfig`,
  `eac3::DecodeOptions`, `damf::Options` and `api::PcmOptions` take
  `aht_coupling_fill`, `damf::Options` takes `trim_mode` and
  `oadec_spatial::DamfOptions` takes `trim`. Code outside the workspace that
  builds them with every field named must name the new ones.
- **Reserved trim codes give no value.** `trim_surround` and `trim_height`
  0 to 3 (ETSI TS 103 420 tables 36 and 37) were read as the decibels of the
  centre table; the code is now kept, `oamd --json` shows it as reserved,
  `*.oamd_reserved_value` says so and the loss ledger counts it. The same
  rule now marks `global_trim_mode` 3, `object_div_code` 0 and
  `zone_constraints_idx` 6 and 7. No output of a stream that decoded before
  changes.
- **An EMDF container is read from the bytes its length declares and no
  further**, and a variable-length field that asks for a group past its
  limit, or whose value does not fit in 32 bits, breaks the container
  instead of being cut or wrapped.
- **`decode --core-only` keeps the channels of the first frame's core**, with
  silence in a channel a later core does not carry, as the decode of the
  programme to a file does. A stream whose core changed its channels in the
  middle could end the decode in a panic (5.1 to fewer channels) or write
  samples under the wrong channel (as many channels, other positions); the
  first is fixed and has a fixture, the second is covered by unit tests
  only, no stream of the corpus having it. A decode of such a stream that
  did not panic before writes other bytes now; where the core does not
  change, nothing does.
- **The release workflow checks a tag before it builds, and the archive
  before it publishes.** A tag `v*` is refused unless it is a commit of
  `main`, the version in `Cargo.toml` names it, a run of CI on `main` has
  passed for that commit, and it has no release yet. Each archive is
  unpacked again after it is packed: it must hold its four files as the tag
  has them and hash to its `.sha256`, and the binary that came out of it
  must write the recorded transcripts of the fixtures
  (`OADEC_TRANSCRIPT_BIN`, `docs/testing-tools.md`). The two builds may only
  read the repository; one job after them publishes the four files at once
  and cannot replace a file of a release that exists. The manual run is
  gone. 0.10.0 and the releases before it were built by the workflow as it
  was, and checked by hand.
- **The actions of the three workflows are named by commit**, with the
  version each commit is beside it, where they were named by a major version
  tag that can be moved.

## [0.10.0] - 2026-11-28

### Added

- **A stream decoded as it arrives.** `decode --format pcm` and `wav` read
  their stream once, from a file or from standard input, and `-o -` writes
  the samples to standard output unit by unit, a WAVE header of unknown
  length first for `wav`. The memory of a run does not grow with its stream.
  The checks of `verify` run beside the decode and are told before the
  samples of each unit, so the bytes, the report and the exit code are the
  same on every run. A receiver that closes the pipe early ends the run with
  exit 141. A decode of a file to a file with none of the options of this
  path decodes as it did (`docs/streaming.md`, `docs/exit-codes.md`).
- **`--on-layout-change stop|fixed|split`.** What a sample decode does where
  the channels or the sampling frequency of its stream change: end there and
  exit 7, keep the first layout (E-AC-3 only), or follow the change into a
  new file, `OUT.002.wav` and on. A change that was followed is not a fault
  by itself; a TrueHD decoder follows it from the unit that carries it, and
  an E-AC-3 programme gives each frame group its own channels.
- **The reports read a stream on standard input once.** `info`, `verify`
  (with and without `--decode`), `emdf`, `oamd` and `au` read a stream piped
  in as it comes and no longer hold it whole: of a TrueHD stream of 2.6 GB
  they hold 17 MiB at the peak where they held 2.5 GB (release build). What
  they print and their exit codes are those of a file of the same bytes. What
  a report keeps of every unit still grows a little with the stream (the
  event times of `emdf` of E-AC-3, eight bytes a block of object metadata),
  and `--trace-fifo` and `--max-per-rule 0` keep a row or a finding for every
  unit. `emdf` and `oamd` of an E-AC-3 stream take 1.8 times as long piped in
  as from a file. A command that has what it needs before the stream ends
  (`au`, a refused option) no longer reads the rest. New calls
  `api::{info_from, verify_from, oamd_from, emdf_from}`; `pipeline` and
  `spool` in the engine (`docs/streaming.md`).
- **`decode -p all`.** Every presentation of a TrueHD stream in one pass, a
  file each (`OUT.p0.wav` and on), each with the bytes and the verdict of a
  decode of it alone. A strict decode of the same pass
  (`MultiDecoder::decode`), where each presentation stops at its first fault
  as a decoder of its own does, is in the library, and a test holds it to
  the checks `verify --decode` makes.
- **`decode -p all` takes `--json` and `--report`.** The stream is then read
  once, as a stream; the report holds an entry for every member, programme or
  presentation, by id in ascending order, each the report of the decode of
  that member alone with its `id` and `file`, and `combined_exit_code`.
- **`--programme N`.** `decode`, `compare`, `info` and `verify` choose the
  programme of an E-AC-3 stream by the id of its independent substream. A
  programme the stream does not carry is exit 2, with the ids it does carry.
- **`decode --programme all`.** Every programme of an AC-3 or E-AC-3 stream
  from one read of it, from a file or from standard input, a file each
  (`OUT.g0.wav`, `OUT.g2.wav` and on, by the id of the programme's
  independent substream), each with the bytes and the exit code of a decode
  of that programme alone (`--programme N`). The frames are found once and
  each programme has a decoder of its own; the memory of a run does not grow
  with its stream. The evidence of several programmes is synthetic only:
  the local corpus holds no stream of more than one programme, so the tests
  write theirs from fixtures, renumbering and interleaving their frame
  groups; 125 of 125 streams of one programme or presentation of the local
  corpus decode to the files of the decode of one
  (`docs/streaming.md`, `docs/audit/evidence/round-4-2026-11/p1-every-programme.json`).
- **`decode --decorrelate`, experimental and off by default.** A decode of
  an AC-3 or E-AC-3 stream to samples (`--format wav` or `pcm`, to a file or
  to standard output) decorrelates the coupled channels of an E-AC-3
  programme that is its independent substream alone, in 2/0 or 3/2, as
  Dolby's decoders were measured to do. Its weight is this decoder's
  estimate fitted on measurements, and a decode with it is not claimed to
  equal Dolby's: the fit holds on the test streams it was made on, and on a
  stereo stream of a commercial release the decode with the option was
  measured further from Dolby's than the decode without it (`docs/eac3.md`
  has the figures). Each independent frame waits for the frame after it, which
  says whether the programme has a dependent substream; one that has is
  decoded as without the option, and so is an AC-3 stream, `--core-only`
  included. The summary and the JSON report say, for the programme, in how
  many frames it was applied and why not in the others. An object output
  and a TrueHD stream refuse it (exit 2). Without it nothing waits and
  nothing changes (`docs/eac3.md`, `docs/streaming.md`).
- **`verify` checks `block_header_crc` of protected TrueHD blocks**
  (`block.header_crc`, error). The rule was confirmed against Dolby's decoder
  as a black box: it accepts written streams whose check bytes follow it,
  bit-exact, and refuses a stream with a wrong check byte; and it refuses a
  stream whose `block_data_bits` counts its own 16 bits, so the field counts
  the block data alone. No real stream carries the field. `oadec-synth` writes
  protected blocks with their check
  (`docs/audit/evidence/round-4-2026-11/p4-block-header-crc.json`).
- **`verify` says when an object metadata payload was read on past something
  the standard does not define**: a syntax version other than 0
  (`evo.oamd_version`, `oamd.version`) and a reserved `object_size_idx` or
  `object_div_mode` (`evo.oamd_reserved_value`, `oamd.reserved_value`). All
  four are warnings: they are listed in the report and fail a stream only at
  `--fail-on warning` or below. No stream of the corpus has either.
- **The loss ledger counts what it dropped without a word.** Six kinds are
  new: additional table data, alternate object data, elements without a
  syntax, the bed channel distribution, reserved data, and a reserved zone
  index read as all; the first state of a bed channel is counted where an ADM
  file loses it. None of them is a declared loss of exit 4, and no byte of a
  DAMF set or an ADM file changes. The loss report has a schema
  (`docs/schemas/loss-report.schema.json`) and says `"schema": 2`.
- **An ADM file is counted against the limits of the Dolby profile** when it
  is closed (123 elements of a kind, 128 channels); what exceeds one is a
  line on standard error, and the exit code is not changed by it.
- **The programme model keeps what no output writes**: distance, divergence,
  the trim configuration, the bed channel distribution and the screen
  reference flag, beside the state the outputs are written from.
- **ISF channels are named.** The intermediate-spatial-format channels of the
  16-channel presentation of a TrueHD stream are decoded and labelled `M1`
  and on (MULZ) in PCM and WAVE output; `info` and `oamd` name the ISF type
  and its channels. DAMF and ADM still cannot place them (`--isf error` or
  `drop`); there is no `--isf objects`, since no public source gives the ring
  elevations or channel positions. `oadec-synth` writes the 16-channel
  presentation with ISF channels (`docs/oamd.md`).
- **JOC downmix configurations 1 and 2 are tested.** Checked on authored
  streams against the standard, not against Dolby: an independent reference
  of TS 103 420 clauses 6.5 and 6.6 (`tools/joc_reference.py`) agrees with
  the matrices within 1e-12 in f64 over 13 cases, and the objects match their
  downmix channel through the filter banks to 309 dB. Against the core channel
  itself they reach 75 to 87 dB, which is the floor of the banks: their
  prototype window reconstructs at 75.7 dB, measured, a property and not an
  error. The temporal interpolation of two data points is checked the same
  way, and is not measured against Dolby, whose decoder discards a rewritten
  payload. New fixture `joc-512-tones.ec3` (5.1.2, AC-3 core, configuration 4)
  (`docs/joc.md`).
- **A read-only tap on the JOC object path**, for measuring against Dolby's
  decoder: `eac3_objects::{JocTap, joc_pcm_tapped, tap_to_dir}`, the example
  `joc_tap`, and the hidden `decode --joc-tap <DIR>`, which writes the dump
  after the decode in a decode of its own. No default output changes. A dump
  holds the objects of the whole stream in memory: it is for a clip.
- **`tools/ecpl_reference.py`**, an independent reference of enhanced
  coupling written from ATSC A/52:2018, with 15 cases and their answers in the
  repository.
- **`eac3-ecpl-inject --plan <FILE>`.** A plan file sets every enhanced
  coupling code, flag, reuse and converted frame it names; the shape flags
  fill in what it leaves out. A directive the file names wins over the shape
  flags, and `walk` asks for what the flags give. A plan that cannot be read,
  an unknown directive and a code out of range are refused by name (exit 2),
  and nothing is written. Without `--plan` the output is what it was
  (`docs/eac3.md`).
- **`eac3-ecpl-inject --plan`** takes `amp pattern`, `band`, `channel`,
  `rest`, `target standard` and `seed zero`; `target standard` writes the
  standard coupling twin of an enhanced coupling stream and refuses an
  amplitude rule that differs by band. `tools/ecpl_amp_sweep.py`,
  `ecpl_carriers.py`, `ecpl_signals.py` and `ecpl_promotion.py` are the
  measurement of round 5. `oadec_eac3::ecpl::Model` has one value, `Off`: no
  model of Dolby's enhanced coupling decode was promoted.
- **A writer of object metadata payloads for the tests**
  (`oadec_synth::oamd`), written from ETSI TS 103 420 V1.2.1 without the
  parser's source, with payloads worked out by hand from the standard and 51
  Dolby-written payloads it writes again byte for byte. The loss ledger is
  tested from payload bytes with it, and the payloads seed the `oamd_parse`
  fuzz target.
- **Fuzz targets** for the decoder of several presentations, the stream
  decoder pushed bytes in pieces, and the programme decoder with its default
  configuration against the one it always had; a bench of four
  presentations in one pass against four decoders one after another. The
  target of the programme decoder's configurations holds the decoder that
  makes each independent frame wait, with the decorrelation off, to the one
  that does not, group for group and sample for sample.
- **Two fuzz targets**, sixteen in all: `pipeline_push` and `spool_merge`.
- **`tools/measure/`**, measurements against Dolby's tools that refuse to run
  unless the tools are the ones a local lock names by SHA-256, and write
  evidence that names each tool by version and digest and no path. The
  measurements of round 6 against Dolby Media Encoder 4.0 and Dolby Reference
  Player 4.3 are in `docs/audit/evidence/round-6-2026-11/`; what could not be
  measured is recorded as that, and no row of the conformance matrix changed
  its verdict.

### Changed

- **The exit code of a decode of every member** (`-p all`, `--programme
  all`) is the one whose meaning weighs most, not the largest number: 2 if
  any member's decode could not go on, else 7 if any member is faulty, else 4
  if any has a declared loss, else 0. A member that cannot go on is that
  member's; the others are decoded on (`docs/exit-codes.md`).
- **ISF codes outside table 19 are reserved.** `16ch_intermediate_spatial_format`
  0, 1 and 5 of a TrueHD major sync are reserved (TrueHD description, table
  19): `info` says so, and DAMF and ADM refuse them, and a programme whose
  bed, ISF and dynamic objects do not add up to the presentation's channels,
  by name.
- **A missing JOC downmix channel is refused by its table 47 names** (for
  example `Tfl, Tfr`), and `eac3-joc-config` refuses to relabel a payload with
  a configuration of another channel count, which used to write an unreadable
  matrix.
- **An object metadata payload with a reserved `object_size_idx` (3), or with
  an extended object element before its object element, is read** where it was
  refused (exit 7): the size reads as none and is marked, the element is kept
  as its bytes, and the rest of the payload, every other object of it, is
  read. The loss ledger counts both (`reserved-data-dropped`,
  `unknown-element-dropped`), and `verify` warns of the reserved size.
- **A reserved `object_div_mode` (3) no longer takes the value of table 42.**
  Its code is read and kept, the divergence reads as 0, and the loss ledger
  counts it as `reserved-data-dropped` where it counted a divergence.
- **An extended object element after a second object element is not read**
  against objects it was not written for; it is kept as its bytes and counted
  as `alternate-object-data-dropped`.
- **The DAMF and the ADM writer refuse a programme in which two bed instances
  carry the same channel**, before they write anything: the second instance
  used to overwrite the first without a word. That a decode of such a stream
  ends with exit code 2 was read from the code; no such stream could be made
  to run it.
- **`--ecpl-spec` follows ATSC A/52:2018.** ETSI TS 102 366 V1.2.1 differs
  from it in two lines of the pseudo-code, the signs of the two chaos terms;
  `docs/eac3.md` quotes both. The default decode, the one Dolby's decoders
  were measured to make, is unchanged.
- `tools/damf_key_probe.py`, `interop.py` and `warp_roundtrip.py` end with
  exit 3 when the Dolby encoder they need is not where `DME_DEE` says,
  instead of a traceback or an empty row.
- **`tools/media_regression.sh` does not pass over a step that could not
  run.** Where the Python environment of the ADM audit is not in the media
  directory the ADM stage was printed as skipped and the run ended 0. It is
  now named as a step that could not run and the run ends with exit code 3,
  unless a step failed, which is still 1.
- **The README and the audit documents say what was measured last.** The
  JOC object figures are those of the 127 library tracks and not of
  September; enhanced coupling is described by its three rows of the
  conformance matrix, one of them not met; the ADM matrix of the September
  audit is marked as that. The libFuzzer runs of all fourteen targets are
  recorded (`docs/audit/evidence/round-5-2026-11/p0-libfuzzer-runs.json`).

### Fixed

- **A partial update of an object's gain and priority read the two the wrong
  way round.** `obj_basic_info[]` was read with the gain flag first; table 30
  and the rule every other flag array is read by put the priority flag first.
  Only an update with status "mixed" sends the array, and no stream of the
  corpus or of the library census has one. The rule itself, element 0 first,
  is measured on Dolby streams for one array only (`docs/oamd.md`).
- **A change of layout in one programme of a stream of several** was told at
  the start of another programme's frame group (`config_change.byte_offset`
  of `--json` and `--report`), and the starts of the frame groups were held
  for the length of the stream. Streams of one programme report as before.
- **`--ecpl-spec`: every coupled channel draws its own transient random
  values** (A/52:2018 clause E.3.5.5.3), and a frame without enhanced
  coupling, standard coupling or a concealed frame, gives the next enhanced
  coupling block a zero predecessor.
- **`eac3-ecpl-inject` converts 2/0 streams.** It left the `phsflginu` bit of
  the standard strategy in place, and no frame of a converted stereo stream
  decoded.

## [0.9.1] - 2026-11-17

### Fixed

- **A frame that will not decode keeps its place.** A frame of the
  independent substream of an AC-3 or E-AC-3 stream that would not decode was
  left out of what was written, so a decode was 1536 samples a frame shorter
  than its stream and everything after the frame came out that much early.
  Two tracks of a shelf read whole had three such frames, where FFmpeg and
  Dolby's decoder write 1536 samples for every frame. A frame of silence
  stands in its place now, as silence stands in the place of a TrueHD access
  unit that does not decode: coefficients that are all zero, taken through
  the transform, so the frames beside it fade into it. The samples and the
  objects are as long as the stream. The frame is counted and its checksum
  is still read, so a frame that would not decode and fails its checksum is
  reported as both; a decode says what it wrote in their place (`Concealed:`)
  and exits 7 as before. A frame of a dependent substream that will not
  decode is still left out of its group, where the programme falls back on
  its core (`docs/eac3.md`,
  `docs/audit/evidence/engine-round-2026-11/63-a-frame-that-will-not-decode-keeps-its-place.json`).

- **A mantissa code above its range decodes, as Dolby's decoder decodes it.**
  Five quantisers of AC-3 have codes the standard gives no meaning: the groups
  of three 3-level mantissas above 26, of three 5-level above 124 and of two
  11-level above 120, and the codes 7 and 15 of a 7-level and a 15-level
  mantissa. A frame with one was refused, and one track of a shelf read whole
  has such a frame, its checksums right, which FFmpeg and Dolby's decoder
  decode. Dolby's decoder reads every mantissa of such a code as the top level
  of its quantiser: each of the seventeen codes was written into a frame of a
  clean stream and the mantissas solved for, and with those values the frame
  stands against Dolby's decode at 128.7 dB where the frames before it stand
  at 127.5. The decoder reads the code as the highest of its range, which
  comes to the same, and the stream says among its coding tools that it has
  one (`mantissa-code-above-range`). The track decodes with every frame in its
  place and stands against Dolby's decode at 118.5 dB at the median over its
  whole length, where it fell to 55.0 after the frame (`docs/eac3.md`,
  `docs/audit/evidence/engine-round-2026-11/64-mantissa-codes-above-their-range.json`).

### Added

- **`tools/sweep.py` reads a library whole, and `tools/whole_tracks.py` holds
  the whole tracks against their heads.** With `--seconds 0` every track is
  read from its first byte to its last: the tracks of a file are cut in one
  reading of it and examined while the next file is read, the report is
  written file by file so that a sweep run again goes on where it stopped
  (`--stop-file` ends it after the file in hand), and `--low-priority` puts it
  in the background mode of the system, behind everything else on the machine.
  A row has what its track says of its downmix and of its dialogue level.
  `tools/whole_tracks.py` says what the whole tracks hold that their first
  minute does not: the tracks that are not clean for their length, every rule
  and coding tool with the tracks whose head does not have it, the places
  where the timing of a TrueHD track jumps, the counters of the syntax census
  no head has, and the tracks that say something in part of their frames. One
  shelf was read: 294 files, 1210 tracks, 2702.7 hours against the 19.9 of
  their heads. 14 tracks are not clean for their length, 13 of them clean for
  a minute: four TrueHD tracks damaged at 18 of their seamless branches, in
  the file; one that is two encodings end to end; seven AC-3 tracks with 1472
  frames that end inside their closing bits, which decode as Dolby's decoder
  decodes them; and four AC-3 tracks, two of them among the seven, with ten
  frames that fail a checksum or would not decode. Two things in it were this
  decoder's and are corrected: it would not decode a frame the two other
  decoders decode, and it left a frame it would not decode out of what it
  wrote, where they keep the length of the track (above;
  `docs/testing-tools.md`,
  `docs/audit/evidence/engine-round-2026-11/62-a-library-read-from-end-to-end.json`).

## [0.9.0] - 2026-11-16

### Added

- **`tools/encoder_arguments.py` writes what a stream says of its programme
  as the arguments an encoder takes.** A master has no field for the dialogue
  normalisation, the downmix a stream prefers and its levels, or the DRC
  profiles, so the encoder of a second generation measures the first anew and
  takes its defaults for the rest. The tool reads them with `info`, `emdf`
  and `oamd` and writes them as the options of Dolby's encoders, for a field
  the stream says one thing of, and names what it leaves to the encoder.
  `tools/interop.py programme` measures what comes back: of twelve first
  streams with a programme of their own, a second generation says the first's
  dialogue normalisation in 3 and its downmix and DRC profiles in none when
  its encoder is told nothing, and all of them in 12 of 12 when it is told
  the arguments. Both encoders take a dialogue normalisation by hand
  (`--loudness-management skip:custom_dialnorm=`), the E-AC-3 one without
  naming it in its help, and one that is told measures nothing: its stream
  has no true peak (`docs/dolby-tools.md`,
  `docs/audit/evidence/engine-round-2026-11/60-what-a-second-generation-says-of-the-programme.json`).
- **`tools/resolve_import.py` asks DaVinci Resolve what it reads of a
  master.** Through the scripting interface of Resolve Studio, as a black
  box: what the program says of each file it imports, and with `--render`
  the sound it makes of each, held sample by sample between files that say
  one programme. The program takes the ADM file this decoder writes as a
  Dolby Atmos master, and renders it to the samples it renders the ADM file
  of Dolby's Conversion Tool of the same programme to, 11 programmes of 11
  in all twelve channels (`docs/testing-tools.md`,
  `docs/audit/evidence/engine-round-2026-11/59-what-another-program-reads-of-the-adm-file.json`).
- **`info` and `verify` report what a stream says of its downmix to two
  channels.** The downmix a stream prefers and the levels of the centre and
  of the surround channels in an Lt/Rt and in an Lo/Ro downmix, which AC-3
  has in the first extra word of its alternate syntax and E-AC-3 in its
  mixing metadata (TS 102 366 clauses D.1.3 and E.1.2.2), were read past. A
  `Downmix:` line and `downmix` in the JSON have them now, with the number of
  frames that say each thing: the downmix by its name, the levels in dB by
  tables D.1.1 to D.1.5, and the codes as they stand in the stream. A decode
  of such a stream prints the line with the rest of what it says of the
  stream. No delivery depends on them: over the 136 streams of the corpus the
  reports gain the field and the line, and no delivered byte and no exit code
  moves. Of 22 streams that Dolby's three encoders wrote
  with every value of every one of the five options among them, each says in
  every frame what its encoder was told (`docs/eac3.md`,
  `docs/audit/evidence/engine-round-2026-11/58-what-a-stream-says-of-its-downmix.json`).
- **One set of calls over every stream, and errors that say which kind of
  thing went wrong.** `api` is the commands as calls, family by family. At
  the root of `oadec-engine` are five calls for a caller that is no command
  line: `probe`, which says what a stream is (`TrueHd`, `Mlp`, `Ac3`, `Eac3`)
  and hands back what `info` reports; `verify`, whose `VerifyReport` has the
  same fields whichever family the stream is of (whether it is clean, the
  first thing found wrong, the findings counted by severity and by rule, the
  coverage, the damaged stretches, the census, what the protection fields
  say, and the whole report); `decode` and `decode_objects`; and `metadata`,
  which is what `oamd` and `emdf` report. What a call could not do is an
  `Error` of one of four kinds, `Io`, `NoStream`, `Refused` or `Stream`,
  written in one line as the command line writes it, and so naming no
  source. A refusal and a source without a stream are marked where they
  arise, and the command line says and exits as it did. A stream with frames
  none of which decodes, of which the commands print no report, is an
  `Error::Stream` of `probe` and `verify` (`docs/testing-tools.md`,
  `docs/audit/evidence/engine-round-2026-11/56-one-set-of-calls-whatever-the-stream.json`).
- **CI holds the lock of the fuzz workspace to what cargo resolves.**
  `fuzz/` has a lock of its own, nothing that builds it asks for the lock as
  it stands, and its workflow runs only when the targets change, so a crate
  that gained or lost a dependency left the file saying what was no longer
  so: it went on naming the command line's crate and its parser after the
  engine had moved out. A job of the CI workflow resolves it with `--locked`
  on every pull request.

- **`tools/interop.py` runs scenes through Dolby's encoders and back, and
  holds what comes back to the scene.** 51 scenes have every pair of values of
  seven axes in them: the frame rate a master names, its bed, the number of
  its objects, how they move, what is said of one besides its place, whether
  the elements sound together or in turn, and what the encoder is told. Each
  went five ways: to E-AC-3 JOC, to the same through the Conversion Tool, as
  a second generation through `oadec`'s master and through its ADM, and to
  TrueHD. Every master was taken, and all 269 streams are clean to `verify` and
  decode at exit 0. Dolby's object decode lines up with ours at lag 0 on all
  51 E-AC-3 streams, the furthest element 54,85 to 110,76 dB from it. An
  object that sounds alone and of which the scene says nothing but a place
  comes back in one element and at the place, 296 rests of 296, within
  0,22 dB of its tone, and its 54 moves are all made, 896 to 3776 samples
  after the master's. Through the Conversion Tool the stream is the same
  bytes as from the master, and the second generations made from our master
  and from our ADM are the same bytes as each other, 51 of 51 both.

  A stream carries none of what a master says of an object besides its
  place. The encoders render a lock to a channel, a zone and a size into
  places and elements and drop a gain; 33 probes of one object alone say how,
  through each encoder. The bed of every stream is the LFE: the other
  channels of a master's bed come back as objects at their speakers' places.
  A rate of 384 kbit/s writes eleven objects and every other fifteen; a
  master at 96 kHz is refused by both encoders. A second generation has the
  dialogue normalisation the encoder measures of it, another than the first
  in 19 rows of 51. The TrueHD encoder's streams
  of one master are not the same bytes from run to run, in a reserved bit of
  the directory, and decode to the same samples
  (`docs/dolby-tools.md`, `docs/testing-tools.md`,
  `docs/audit/evidence/engine-round-2026-11/54-scenes-through-the-encoders-and-back.json`).

- **A scene of `oadec atmos-author` can say more of its master**: the frame
  rate and the warp mode it names, a lock to a channel and a zone in a state
  of an object, a signal for a channel of the bed, and for a tone the sample
  it begins at and the sample it has ended by, between which it comes and
  goes over a hundredth of a second. A scene that says none of these writes
  the master it wrote.

- **What Dolby's decoders do to the coupled channels of an E-AC-3 stream is
  measured, and `tools/coupling_mix.py` measures it.** With the dither of
  both decoders the same, the coupled region of an E-AC-3 stream stood far
  from Dolby's decode where the same source as AC-3 stood on it. It is a
  decorrelation: for a coupled coefficient `X` Dolby's decoders write
  `a X + b D(X)` with `a^2 + b^2 = 1`, `D` an all-pass of three poles along
  the blocks after a delay of one block (a real pole at 0,7555, a pair at
  radius 0,7237 and 117,18 degrees), the pair another for every block and
  coupling sub-band of twelve coefficients, and the second channel of a
  stereo stream taking `b` with the other sign. The tool fits the filter and
  the pairs from two decodes of a stream. On four test streams the fitted
  taps are that all-pass to 0,00002 and the model gives Dolby's coefficients
  to 89 to 95 dB. What sets it off is what the channels have of their own
  under the coupling begin frequency. Of fifteen test signals, which the
  tool writes, the ten whose channels have nothing of their own there, or
  little, stand at 90 to 113 dB in the coupled region but for one block of
  one of them, and the five that have stand at 0,1 to 6,3 dB in the channels
  that have; as AC-3 all fifteen stand at 89 to 114. The decode filter of
  the Dolby Encoding Engine and the element of the Reference Player do the
  same to 24 bits. The core the objects of a JOC stream are made of is left
  plain.

  oadec does not do it: the rule for the pair is not read, and it is Dolby's
  own, outside the standard (two of its patents describe a decoder of this
  shape). A decode here is the standard's and FFmpeg's, and the conformance
  matrix says so where it said "unknown" (`docs/eac3.md`,
  `docs/audit/evidence/engine-round-2026-11/52-what-dolbys-decoders-do-to-coupled-channels.json`).

- **`tools/dither_probe.py` reads off a decode what a decoder draws where a
  stream has no bits.** A decoder that writes the same samples every time
  draws a sequence that can be read: for a stream in which no mantissa has a
  bit the output is the dither and nothing else, and the transform takes it
  back to the coefficients it was made of. `read` says of such a decode how
  fine the values are, how they are spread, after how many the run comes
  round again, the rule that takes the rank of one value to the next, which
  generator of 16 bits gives every block of every channel as a run, and the
  state each block starts from. `against` takes any stream: another
  decoder's decode, this one's with its dither and without, and for every
  channel what each adds and what is left of the other's once this one's is
  taken out. Asked of a decode made from the generator it holds, it gives
  the generator, the states and the seeds back.

- **`oadec-synth` writes AC-3 frames that ask for dither**, and the stream a
  decoder's dither is read off. `Ac3Layout::dither` names the channels whose
  blocks set `dithflag`; `write_without_a_bit` writes a stream in which no
  mantissa has a bit, at one exponent; and the example `dither_probe` writes
  it to a file (`cargo run -p oadec-synth --example dither_probe`). The
  recipes and the probes of the crate ask for none and are the same bytes.

- **`tools/joc_clip_gain.py` reads off a decode when and how the clip gain
  was put back.** The decode without the gain is what the gain is applied to,
  so another decoder's objects over it are the gain as that decoder applies
  it. The tool solves for it in steps of a few samples around every change
  that stands alone, the LFE and the objects apart, and says whether the gain
  is the value of the payload where it holds. Asked of this decoder's own
  decode it gives back the line this decoder draws.

- **`--joc-low-fir`, hidden, puts an operator from a file on the lowest
  subband**, and `tools/gen_joc_quadrature.py` solves for the one Dolby's
  decoder applies. The file is a tap a line, real part then imaginary part,
  an odd number of them and 21 or more; every channel is held back by half
  its length and the matrices follow. It is announced on stderr and recorded
  in the loss report as the other measurement overrides are, refused beside
  `--flat-quadrature` or `--joc-low-band`, and refused where there is no JOC
  decode to reach. The tool decodes a stream with one tap at a time and
  takes the combination that comes closest to Dolby's objects; asked for an
  operator drawn at random out of this decoder's own objects, it gives the
  taps back to a part in a hundred million.

- **`tools/joc_bands.py` says where two decodes of the objects of a stream
  differ.** For every object: the signal-to-noise ratio in each of 64 bands
  of 375 Hz; the same after the best linear fit, which is a gain for every
  1,46 Hz and tells a difference a filter makes good from one that no filter
  does; the gain and the phase of that fit; all of it again below 750 Hz in
  steps of 11,7 Hz; and how far the correlation of every pair of objects is
  from the reference's, band by band. It is held to seven pairs of signals
  whose answer is known. Over the 127 tracks of a library that Dolby's decoder
  gives objects for, the lowest band is where our objects are furthest from
  Dolby's, 55.9 dB at the median against 71.4 for the bands above it,
  and no filter on an object makes it good (`docs/joc.md`,
  `docs/audit/evidence/engine-round-2026-11/48-where-the-objects-are-far-from-dolby.json`).
- **`tools/packed.py` reads what the compiler made of a procedure from the
  linked binary.** For every procedure whose name holds a given string it
  counts the floating-point instructions that take one number at a time,
  those that take two, and those that only move numbers between the halves
  of a register. It reads a Windows executable and the debug file beside it
  with `llvm-pdbutil` and `llvm-objdump`.
- **`tools/kernels.py` runs the kernels on cores of one kind.** It runs
  `cargo bench -p oadec-bench` several times, bound with `--affinity` to the
  processors of a mask, and gives every kernel as the least of the medians
  of its runs with the largest beside it, marking a kernel whose runs are
  far apart. The benchmark has three kernels more: the CRC-16 of the AC-3
  family, the CRC-8 of a TrueHD substream segment and its parity, each over
  a megabyte.
- **What a major sync says of the stream, in `info`.** `format_info` has a
  modifier for each of the two-, six- and eight-channel presentations, which
  says what the channels hold: of two channels, stereo, Lt/Rt, a binaural
  pair or mono; of five and one, whether Surround EX or Pro Logic is folded
  into the surrounds. `info` prints the three as coded and with the meaning
  the tables of the description give them for the channels at hand
  (`Channel modifiers:`), and `info --json` carries `format_info` field by
  field and a `modifier` and `modifier_meaning` for every presentation. It
  also says when a heavy dynamic range control is announced and how many
  restart headers carry its update (`Heavy DRC:`; `heavy_drc_announced`,
  `heavy_drc_updates`), and when the stream says its delay through the
  decoder buffer is constant (`Buffer delay:`; `constant_delay_declared`).
  No line `info` printed before has changed. Counted over the corpus and the
  first minute of 157 library tracks: 8 streams and 11 tracks call their
  two-channel presentation Lt/Rt, 8 and 37 call their five and one Surround
  EX or Pro Logic IIx encoded, and every eight-channel presentation with
  back channels, 43 and 140, codes 00, where the description gives the field
  no meaning (`docs/truehd.md`, `tools/declared.py`,
  `docs/audit/evidence/engine-round-2026-11/35-what-a-major-sync-declares.json`).
- **A stream that says its delay is constant is held to it.** Bit 15 of the
  `flags` of a major sync says the delay through the decoder buffer is one
  value for the whole stream, and nothing checked it. `verify` files a unit
  that waits for another time than the unit before it, under a major sync
  that says so, at `info`: `buffer.latency_not_constant`. No stream sets the
  bit, in the corpus or in the library, so the rule is measured on copies of
  two fixtures against a count made from the timing fields alone
  (`tools/delay_oracle.py`): 1 042 changes in the stream Dolby's encoder
  wrote and 1 042 findings, none in the one FFmpeg's encoder wrote and none
  found. `truehdd` in its strict mode refuses the first copy at the unit the
  rule names first; FFmpeg and the Dolby decoder play it as they play the
  fixture, which is why the finding is information.
- **The bits of `flags` without a meaning are reserved bits like the
  others.** `sync.reserved_bits` files bit 14 in an FBA major sync, where it
  marks nothing, and bits 10 to 0. No stream sets one: the only bits of
  `flags` set in the corpus and in the library are 12 and, in the FBB
  streams, 14. `tools/sweep.py` writes what the major sync of a track says
  into its row (`declared`, `delay_samples`), and `tools/declared.py` adds
  the rows up.
- **A reserved bit that is set is said.** The description of the TrueHD
  bitstream reserves fields of the major sync, of its channel meaning and of
  the restart header, and says a parser ignores them. `verify` files one
  that is set, at its access unit and at `info`: `sync.reserved_bits`,
  `sync.channel_meaning_reserved` and `restart.reserved_bits`. The census
  counted all but one of these fields already; the two low bits of
  `substream_info`, which the description reserves as well, are counted too
  (`substream_info_reserved_nonzero`). No real stream sets one: not one of
  71 916 major syncs and 282 184 restart headers of the corpus, nor of 92 101
  and 340 180 in the first minute of 157 library tracks. Two bits the syntax
  calls reserved are no rule, because encoders set them all the time: the
  reserved bit of a directory entry and `hires_output_timing`
  (`docs/truehd.md`,
  `docs/audit/evidence/engine-round-2026-11/34-reserved-bits.json`).
- **What an Evolution frame declares of itself, as rules.** The frame of a
  TrueHD access unit is the container of an E-AC-3 skip field without its
  sync word, and says the same three things of itself. `verify` counted them
  (`extra.protection`) and filed one rule, `evo.protection_reserved`. It
  files two more, at `info`, as on a stream of the AC-3 family:
  `evo.syntax_version` for a frame of another syntax version than 0, and
  `evo.protection_changed` for one that declares another key identifier or
  word length than the frame before it. No verdict moves, `--fail-on info`
  aside, and no protection word is read. A test makes each of the three from
  the fixture, and the older rule has the mutation it lacked. Counted over
  the corpus and the first minute of 157 library tracks: of 227 395 frames in
  the one and 256 309 in the other every one names key identifier 0 and a
  primary word of one byte, and none declares anything else than the frame
  before it, so none of the three has fired on a real stream
  (`docs/eac3.md`,
  `docs/audit/evidence/engine-round-2026-11/33-what-an-evolution-frame-declares.json`).
- **What a metadata container declares, and the JOC sequence counter, in
  `verify`.** An EMDF container names the version of its syntax, a key
  identifier and the lengths of its two protection words, and the JOC payload
  of a frame carries a counter that goes up by one with every frame and is 0
  where a bitstream begins or was spliced. `verify` on a stream of the AC-3
  family counts both: `emdf.protection` in the JSON report, as a TrueHD
  report has it for its Evolution frames, with a `Protection:` line in the
  report in words, and `seq_count_first`, `seq_count_restarts` and
  `seq_count_gaps` in `joc`. Five rules file what stands out, at its frame:
  `emdf.syntax_version`, `emdf.protection_reserved`,
  `emdf.protection_changed`, `joc.sequence_restart` and `joc.sequence_gap`.
  They are the first rules of the family that were never a counter, and all
  five are at `info`: they fail nothing but a `verify --fail-on info`. The
  protection words themselves are not read, and the keyed check stays where
  it was, out of reach. Both families also count the containers that declare
  another key or word length than the container before them (`changes`).
  Counted over the corpus and over the first minute of 1 260 library tracks:
  of 79 598 containers in the one and 688 011 in the other not one declares
  anything else than the one before it, two key identifiers are in use and a
  stream has one of them, and the
  counter starts again in three tracks of 128 with JOC, in each over a
  lead-in whose every frame says it is the first; so three of the rules have
  never fired on a real stream, one fires on streams that are sound, and one
  has yet to be seen (`docs/eac3.md`,
  `docs/audit/evidence/engine-round-2026-11/31-ac3-census-rules.json`).
  `tools/rule_census.py` takes streams of both families, and a row of
  `tools/sweep.py` has the rules that fired and what the containers declare.
- **`--fail-on` and `--max-per-rule` on an AC-3 or E-AC-3 stream.** The two
  options that go with named rules were refused on a stream of the AC-3
  family while its checks were counters. They are taken now. At `error`, the
  threshold `verify` has when it is given none, the counters decide as they
  always did; at any other the worst finding does: `--fail-on warning` exits 7
  on a stream whose one finding is an element of a stale size, which every
  command calls clean by default, and `--fail-on fatal` exits 0 on a stream
  with errors, since no rule of the family is fatal. `--max-per-rule` changes
  how many findings of a rule are listed in full, and no count. The report
  names the threshold its verdict has. A decode is given no threshold and
  keeps its verdict. `--require-disc` and `--trace-fifo` are about a TrueHD
  stream and are still refused, in a sentence that says so. A stream whose
  only finding is such a warning is kept with the streams the campaign found
  (`docs/audit/evidence/engine-round-2026-11/27-ac3-threshold.json`).
- **The checks of an AC-3 or E-AC-3 stream have names.** Every check `verify`
  makes on a stream of the AC-3 family was a counter, and what a counter
  meant was said where it was printed. Each is a rule now, as the checks of a
  TrueHD stream are: 26 of them in `crates/oadec-eac3/src/rules.rs`, with a
  stable name (`frame.crc`, `emdf.missing_container`, `program.misaligned`),
  the severity a failure carries, the clause or the measurement it rests on,
  and the counter of `verify --json` it was. A rule of this family also says
  whether a failure is a fault of what a decode delivers: a frame that ends
  inside its tail, a payload configuration outside the table and a complexity
  index that disagrees fail `verify` and leave a decode its verdict, and the
  catalog says so rule by rule. A finding is filed where it was found, the
  frame group or the byte, so the JSON report has the `diagnostics` object a
  TrueHD report has and the text report the `Findings:` and `Rules:` blocks,
  on a stream in which something was found; `oadec rules` lists both
  catalogs, and `docs/conformance-rules.md` has both. No verdict and no exit
  code moves: the counters still decide, and a debug build stops at a rule
  that fired another number of times than its counter counted, which over
  the tests, the campaign and 70 streams of the corpus none did
  (`docs/audit/evidence/engine-round-2026-11/26-ac3-rules.json`).
- **A campaign that puts every changed stream to every command.**
  `oadec_fuzz::parity` asks `info`, `verify`, `verify --decode`, `oamd`,
  `emdf` and every decode about the same bytes, through the calls of
  `oadec_engine::api`, and holds their answers to the policy of the exit codes
  clause by clause. It is a fuzz target like the others (`verdict_parity`,
  with its libFuzzer wrapper) and a seeded campaign in `cargo test`, over
  runs of the fixtures and the streams `oadec-synth` writes, with the
  checksums put right after three changes in four. It found the two faults
  under *Fixed* in its first sixty thousand rounds; with them fixed, 400 000
  rounds over two seeds end without a panic and without a clause broken.
  Beside it, `examples/flips.rs` changes every bit of each of those streams
  in turn and asks the same: 2 194 352 streams, and no clause broken. The streams they
  turned up are kept in `crates/oadec-cli/tests/found`, with what every
  command says of each (`docs/testing-tools.md`, `docs/audit/evidence/engine-round-2026-11/22-verdict-parity.json`).
- **A stream on standard input.** `info`, `verify`, `emdf`, `oamd`, `decode`,
  `compare` and `au` take `-` where they take a file and read the stream
  from standard input, so a track can go from its container to a verdict
  without a file in between: `ffmpeg -i film.mkv -map 0:a:0 -c copy -f truehd
  - | oadec verify -`. A command reads its stream more than once and a pipe
  can be read once, so the stream is taken into memory whole before the
  command starts, in the pieces it arrives in and without a copy, and a
  report calls it `<stdin>`. A terminal on standard input is refused in a
  sentence, not waited on. For every fixture the reports, the exit codes and
  the deliveries of a stream piped in are the ones of its file, and so are
  the reports and the decoded samples of each of the 125 streams of the
  corpus. It costs the size of the stream in memory and no more than 20 MiB
  beside it (`docs/audit/evidence/engine-round-2026-11/21-standard-input.json`).
- **The commands as calls: `oadec_engine::api`.** A test that changed a stream
  and asked two commands about it had to start a process for each question
  and read the answer back out of what was printed. `api::info`,
  `api::verify`, `api::oamd`, `api::emdf`, `api::decode_pcm` and
  `api::decode_objects` do what the commands do and hand back what they
  found: the report, whose `json()` is what `--json` prints; whether the
  stream is clean; the findings of a decode, whose verdict is the exit code.
  A stream comes as a `Source`, a file or bytes in memory. A decode to
  samples writes into a `PcmSink`: `PcmFile` is the file the command writes,
  and `PcmBytes` keeps the samples in memory with what a WAVE header would
  have said of them. The object outputs stay files, because a DAMF set and
  an ADM file are closed by going back over what was written. What a decode
  says while it runs, such as the warning for a channel a WAVE mask cannot
  name, goes line by line to a writer the caller hands in. What the command
  line refuses of an option that does not apply, the call that takes the
  option refuses in the same words. And a call prints nothing. The tests
  hold every call to its command on every fixture: the report field for
  field, the verdict, the bytes of every delivery, the refusals word for
  word, a file against the same bytes in memory. One test runs itself again
  as a process of its own, makes every call there on the fixtures and on
  damaged copies of them, and reads what that process wrote: nothing
  (`docs/testing-tools.md`, `docs/audit/evidence/engine-round-2026-11/20-reports-and-calls.json`).
- **AC-3 frames whose delta bit allocation moves the masking curve, and the
  first AC-3 stream in the tests.** No stream examined applies a delta bit
  allocation and no fixture was an AC-3 stream, so the delta stood on unit
  tests of two functions and nothing decoded an AC-3 frame from its sync word
  to its samples. `oadec-synth` writes such frames now (`bsid` 8, two
  channels, no coupling): a block is told its exponents and what every
  mantissa is to be, the bit allocation of clause 6.2.2 is worked out a
  second time with the delta in it, and what a decoder has to make of the
  frame is known exactly as coefficients and, through an inverse transform
  written from its definition, as samples. Eight references: every state a
  block can leave a channel in, each code of a segment, segments of no
  length, eight segments up to the last band over channels of the widest
  bandwidth, a first block that says nothing, and the three sampling rates.
  FFmpeg's decoder and Dolby's give the samples of every one, as this decoder
  does (`docs/audit/evidence/engine-round-2026-11/16-synthetic-ac3-delta.json`).
  `tools/synth_accept.py` judges AC-3 by signal to noise and records the
  streams in `crates/oadec-synth/specs/ac3.tsv`; `oadec-synth write ac3-delta
  <stream> <samples>` gives a stream with its samples as 32-bit float, and
  `ac3-digests` lists them. Of eighteen mutations of the AC-3 path that went
  into `tools/mutants.py`, fifteen survived the tests as they were; none
  does now.
- **Seven AC-3 probes: what three decoders do where the standard forbids a
  thing or says it twice.** "Reuse" after "none" in one frame: the pseudo
  code of clause 6.2.2.6 applies the stored segments again, as FFmpeg's
  decoder does, and Dolby's keeps "none", which is how the table of the
  field puts it; this decoder read it as the pseudo code has it when the
  probes were written and keeps "none" since (under *Changed*). "Reuse" in a
  first block, which clause 4.4.3.49 forbids: FFmpeg's applies the segments
  of the frame before, Dolby's does not decode the frame, this one applies
  nothing. The reserved code: FFmpeg's gives the frame up, which is what
  clause 4.4.3.48 asks where the coupling channel has it, and Dolby's and
  this one go on with no delta. A segment that runs past the fiftieth band:
  neither outside decoder decodes the frame, and this one applies the part
  within the bands. `verify` has no rule for the last three yet, and the
  tests hold the commands to what they do with each today. On the way,
  Dolby's decoder turned out to hold the levels of the five symmetric
  quantisers to fifteen fractional bits, which is all that separates its
  samples from the writer's (`docs/eac3.md`, *Delta bit allocation, on frames
  written for it*).
- **Streams of two and three substreams, and a reference for every
  presentation.** `oadec-synth` writes a second substream that brings the
  channels to six and a third that brings them to eight, each with matrices
  of its own over every channel so far and the table of dither of a `0x31EB`
  substream. The widest presentation is what the stream is written from. The
  ones under it are whatever their own matrices make of the channels that
  leaves: the writer works them out forwards and hands them back with the
  stream, and a matrix there may weigh its own channel by anything, as a real
  downmix does. Eleven more recipes, 51 in all: six and eight channels as
  encoders lay them out, with two, six and eight matrices, at 48, 96 and
  192 kHz; every dither scale; a bypassed bit, quantiser steps, output shifts
  and channel assignments in the upper substreams; blocks that do not line up
  between substreams; and a second substream with noise channels.
  `tools/synth_accept.py` asks every decoder for each presentation and
  records a line for each, and FFmpeg, `truehdd` and Dolby's decoder each
  give all 25 presentations of the eleven
  (`docs/audit/evidence/engine-round-2026-11/15-synthetic-substreams.json`).
  `oadec-synth write <name>.p<index>` gives the samples of a presentation
  under the widest. Until these streams nothing in the repository held the
  dither of a `0x31EB` matrix to anything: of fifteen mutations of what a
  second and a third substream add to the decoder, eight passed the suite,
  and the tests over the written streams catch all fifteen.
- **The step a substream states for a channel it does not code.** A block of
  an upper substream states a quantiser step for the channels under its own
  as well, and its matrices are cut to it. Encoders repeat there what the
  substream that codes the channel has, with no difference in 138 million
  blocks and channels of 48 streams, so no real stream says which of the two
  a decoder cuts to. The recipe `six-steps-apart` makes them differ, and all
  three outside decoders cut to what the matrix's own substream states, as
  `oadec` does.
- **How encoders lay substreams out, counted.** Over every block of 55
  streams: the restart sync word of each substream, the channels it codes,
  the most matrices in force (2, 6, 8 and 16 from the first substream to the
  fourth) and the most blocks to a segment (2 in every kind); and the
  substreams of a unit restart together, always (`docs/truehd.md`,
  *Substreams and presentations*).
- **Three more probes, ten in all.** A bypassed bit over a quantiser step in
  a second substream (under *Changed*); three blocks to a segment of a
  `0x31EB` substream, one more than the description allows, which all three
  outside decoders read; and nine matrices in a third substream, which
  Dolby's decoder refuses as it does in a first.
- **Probes: streams written past the bounds, to see what a decoder does.**
  A recipe is a reference because outside decoders gave its samples back. A
  probe (`oadec_synth::PROBES`) steps past a bound of the format or into a
  field whose meaning is not public, and nobody's agreement makes it right:
  five blocks to a segment, major syncs closer than eight units, nine
  matrices, and blocks with `error_protect`. What FFmpeg, `truehdd` and
  Dolby's decoder did with each is recorded in
  `crates/oadec-synth/specs/probes.tsv`, and the tests hold the commands to
  what they do today. Dolby's decoder reads five blocks and a major sync in
  every unit, refuses nine matrices, which `verify` lets through without a
  word, and refuses a protected block however its size is counted
  (`docs/truehd.md`, *Probes*;
  `docs/audit/evidence/engine-round-2026-11/12-probes.json`).
- **Three more recipes, of fields no real stream sets.** An output shift
  below nought is a shift to the right: `truehdd` and Dolby's decoder give
  the samples, as `oadec` does, and FFmpeg's decoder takes the shift for
  none. Guard bits sent again, cleared and given up are read alike by all
  four decoders. The update of the heavy dynamic range control in a restart
  header changes no sample in FFmpeg's or Dolby's decoder; `truehdd` refuses
  the bit of the major sync that announces it. 40 recipes and seven probes
  in all.
- **The written streams reach over the channels: matrices, noise, output
  shifts, channel assignments.** `oadec-synth` undoes what it is told to
  write: the output shift is taken off the samples and each matrix is
  inverted, the last first, so the samples of a recipe stay what a decoder
  has to give back. Twelve more recipes, 38 in all: one to eight matrices at
  0 to 14 fractional bits, coefficients on the two noise channels of a
  `0x31EA` substream (which no real stream has), the noise register running
  on or set anew by each restart header, a bypassed bit, a quantiser step
  under a matrix, output shifts, and the two channels sent to each other's
  output. Every one is confirmed by two outside decoders, 33 of the 38 by
  every decoder asked, and `oadec` decodes all 38 to their samples with
  nothing for `verify` to find
  (`docs/audit/evidence/engine-round-2026-11/11-synthetic-matrices.json`).
  `docs/truehd.md` states the matrix syntax of `0x31EA` and the rule of its
  noise register.
- **A bypassed bit over a quantiser step, where Dolby's decoder and the
  public ones part.** A matrix cuts its sum to the quantiser step of the
  channel it writes, and may add one bit sent apart. No real stream has a
  matrix that does both: none of 242.8 million matrices in force in the
  blocks of 55 streams. On a stream that does, FFmpeg and `truehdd` give
  `(sum & mask) + bit`, as `oadec` does, and Dolby's decoder gives
  `sum + bit`, measured on four streams, every sample of each. `oadec`
  follows Dolby's decoder now (under *Changed*), and the stream that asks
  the question is a probe, `probe-bypass-over-step`. The same streams found
  that `truehdd` reads the two noise channels right only at a shift of 0.
- **TrueHD and MLP streams written from recipes.** An encoder chooses, and
  what no encoder chooses no stream carries. `crates/oadec-synth` writes the
  streams: a recipe is a layout, a plan that says what codes each block, and
  the samples, which are known before any decoder has read a byte. The writer
  shares no code with the decoder; it holds the block syntax and the
  arithmetic a second time, from the encoding side, and `docs/truehd.md` now
  states that syntax field by field. The first 26 recipes cover one
  substream without a matrix in both syntaxes: the three code books, the offset at both
  ends of its range, both filters at every order, coded filter states,
  coefficient shifts, quantiser steps, one to four blocks to a unit, the six
  sampling rates, major syncs 8 and 128 units apart, silence and full scale.
  `oadec-synth list`, `write`, `all` and `digests` give them as files.
- **A written stream is a reference only on the word of other decoders.**
  `tools/synth_accept.py` puts every recipe in front of FFmpeg, `truehdd` and
  Dolby's own decoder and compares what each writes with the samples of the
  recipe. Two of them have to give the samples before the digests of the
  stream go into `crates/oadec-synth/specs/digests.tsv`, which the tests hold
  the writer to. All 26 are confirmed, 23 by every decoder asked; `oadec`
  decodes all 26 to their samples and `verify` has nothing to say of any
  (`docs/audit/evidence/engine-round-2026-11/10-synthetic-truehd.json`).
- **What a filter is predicted from after a restart header.** No real stream
  can say: of 282,022 restart headers in 46 streams every one sits in a block
  of eight samples with no filter on any channel, and after those eight a
  decoder that kept its filter histories and one that cleared them are in the
  same state. The recipe `filter-at-restart` has filters in force in the
  block of the restart header. `truehdd` and Dolby's decoder give the samples
  an empty history predicts, as `oadec` does; FFmpeg's decoder keeps the
  histories, gives other samples from the first one after each restart header
  and reports the lossless check as failed. A mutation of `oadec` that keeps
  the histories passed every test there was before this recipe.
- **Checksums can be put right, for tests and for fuzzers.** A stream changed
  on purpose stops every parser at the first checksum over the change, so a
  rule behind a checksum could not be tested and a fuzzer could not reach the
  decoder. `oadec_truehd::Repairer` recomputes what a unit's own bytes
  determine: the CRC-16 of a major sync, the check nibble over the header and
  the directory, the CRC-8 of each restart header, the parity and CRC-8 that
  close a segment, and the nibble and parity byte of the extra data.
  `oadec_eac3::repair::fix_crcs` does the same for a syncframe, `crc1` of an
  AC-3 frame included, which sits in front of what it covers. The hidden
  `oadec repair` applies them to a stream. The lossless check and the keyed
  protection of the metadata are left as they are, on purpose. Over 125
  streams, 9.3 million access units and frames, a repair changes no byte
  (`docs/testing-tools.md`,
  `docs/audit/evidence/engine-round-2026-11/09-checksum-repair.json`).
- **Two fuzz targets that reach behind the checksums.** `truehd_unit_repaired`
  and `truehd_decode_repaired` put the checksums of their input right before
  the parsers and the decoder read it, so a changed coefficient or sample is
  decoded and not replaced by silence.
- **What decoding costs, measured from outside the process.** The only
  figure for speed was the line `verify` prints about itself.
  `tools/bench.py` runs every command as a process of its own and reads its
  wall time, its processor time and the most memory it held from the
  operating system: every presentation of a TrueHD stream, `verify`,
  `verify --decode`, the AC-3 family and both object formats, five runs
  each, the median and the spread. `--refs` times FFmpeg and `truehdd` on
  the same streams for scale, `--compare OLD NEW` runs two binaries turn and
  turn about and says faster or slower only outside the spread, `--report`
  prints a saved run as a table. `crates/oadec-bench` is the other half,
  `cargo bench -p oadec-bench`: the kernels over the committed fixtures,
  in-process, with no dependency.
- **A baseline** (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/08-bench-baseline.json`). TrueHD
  decodes at 63 to 73 times real time at 16 channels and 141 to 526 at two,
  in 30 MiB whatever the width, and both reference decoders take longer on
  the same streams. The AC-3 family is where the time is: its core runs at
  83 to 310 times real time and FFmpeg decodes the same frames 4.7 to 6.8
  times faster. Objects out of JOC come at 26 to 42 times real time, three
  to four times the cost of the channels under them, most of it the filter
  banks.
- **`verify` says which coding tools a TrueHD stream uses, and `verify
  --census` how often.** The parser read every element the descriptions
  define, and nothing said which of them a stream was coded with: "no
  material carries it" was a belief. The `Coding tools:` line (`coverage` in
  `--json`, and in `info --json`) names the prediction filters, the code
  books, quantiser steps, output shifts, the matrix syntaxes and their
  options. `--census` gives the count behind it: for the major syncs, the
  unit directories and each substream, how often each element occurs and with
  which values. A counter ending in `_sent` counts the syntax transmitted,
  every other the state in force. The bits the parser used to pass over are
  kept for it: the reserved bits of the major sync, of a directory entry and
  of a restart header, and the coded state of an IIR filter.
- **What 157 TrueHD tracks use of the syntax, counted.** `tools/sweep.py`
  records the census of every TrueHD track of a library and `tools/census.py`
  adds them up. Over 42.7 million blocks, no track carries error protection,
  a coefficient on a noise channel of a 0x31EA matrix, heavy DRC, a new guard
  byte, a negative output shift, or any bit of `flags` but 12: those are what
  a generated stream has to supply. Two fields the description reserves are
  in ordinary use, in every track: the fourth bit of a directory entry (12
  per cent of the entries) and `hires_output_timing` (40 per cent of the
  restart headers), so a rule that failed a stream for either would fail the
  library
  (`docs/audit/evidence/engine-round-2026-11/05-truehd-syntax-census.json`).
  `tools/cov_regions.py` asks the same of the code: which lines the unit
  tests reach, which the corpus, which neither.
- **Fuzz targets for every parser and decoder, and a seeded fuzz run in
  `cargo test`.** The robustness tests were bit flips driven from Python, one
  process a trial, and asked one thing: no silent exit. A new crate,
  `oadec-fuzz`, holds eight functions that take bytes and assert what has to
  hold of any input: the TrueHD extractor, the access-unit and segment
  parsers, the TrueHD decoder, the EMDF container in both its carriages, the
  OAMD and JOC payloads, and the frame and programme decoders of the AC-3
  family. They assert more than "no panic": a stream read whole and read in
  pieces gives the same units, a segment parses the same with and without the
  place of a failure, two decodes of the same bytes give the same samples.
  The seeded run cuts seeds from the committed fixtures, changes them with a
  generator that has a seed and runs each target on the result, 300 rounds a
  target on every `cargo test` and as many as `OADEC_FUZZ_ITERS` asks. Its
  first long run found the three faults of the extractor fixed below
  (`docs/testing-tools.md`,
  `docs/audit/evidence/engine-round-2026-11/07-fuzz-targets.json`).
- **libFuzzer over the same targets.** `fuzz/` wraps each function for
  `cargo fuzz`, and the `fuzz` workflow runs them on Linux each week, by
  hand, and on a pull request that touches the targets, with the corpus
  seeded from the fixtures. It does not gate other pull requests. With the
  MSVC toolchain libFuzzer links only where the toolset's C++
  AddressSanitizer component is installed, and a target starts only with
  the directory of that component's runtime DLL on `PATH`; with both, the
  ten targets run on Windows as they do on Linux
  (`docs/audit/evidence/engine-round-2026-11/14-libfuzzer-on-msvc.json`).
- **TrueHD at 44.1, 88.2, 176.4 and 192 kHz is tested.** No title in the
  library carries these rates, so the conformance matrix had them as not
  testable. Streams FFmpeg's TrueHD encoder wrote at all six rates it writes,
  2.0 and 5.1, decode identical to the PCM it was given and to FFmpeg's
  decode, every check word holding; four of them are fixtures
  `tests/cli_rates.rs` holds to FFmpeg's samples, their channel labels and the
  rate every output names.
- **`verify --json` counts the frames that apply delta bit allocation**
  (`dba_frames`), as it counts the frames of the other coding tools, and the
  Coding tools line of `verify` ends with that count. `tools/sweep.py
  --codecs` sweeps only the codecs it names, so a sweep for an AC-3 coding
  tool need not cut TrueHD heads.
- **What every command says about the fixtures is held to a transcript.** The
  tests of single fields say that a field is right; none said that nothing
  else moved, which is the claim a change makes when it only moves code,
  raises the toolchain or updates a dependency. `tests/transcripts.rs` runs
  each reporting command and each delivery over every stream under
  `tests/fixtures` and holds the exit code, what was printed and what was
  written to `tests/golden/`. Run time, speed, output directory and the tool's
  version are masked; integer audio is recorded by length and digest, the
  floating-point object audio of an E-AC-3 stream by length alone.
  `OADEC_BLESS=1` records them again (`docs/testing-tools.md`).
- **`tools/old_new.py --decode-all` compares every delivery of two binaries**,
  where `--decode` compared the PCM of one presentation of a TrueHD stream:
  the PCM of presentations 0 to 3, the E-AC-3 programme and its core alone,
  the DAMF set and the ADM file. It hashes every file a command left behind,
  whatever the command named it, reports a command that exits 0 and writes
  nothing, and counts what each kind of delivery compared.

### Changed

- **What the changes of the round come to, from end to end.** The binary
  the baseline was measured with beside the binary at the end of the round,
  over eighteen streams: of 88 commands 77 are faster, 11 are within the
  spread of their runs and none is slower. A decode of the channels of an
  AC-3 or E-AC-3 stream takes 26.2 to 38.6 per cent of the time it took and
  `verify` of one 19.0 to 24.6; the objects out of JOC take 48.8 to 50.3,
  with more done to them than at the baseline; a TrueHD presentation takes
  86 to 99 per cent, and `verify --decode` of a TrueHD stream 31.6 to 52.5,
  for nine mebibytes more (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/57-the-round-from-end-to-end.json`).
  The report of the round is `docs/audit/2026-11-engine-round-report.md`.
- **The engine is a crate of its own, `oadec-engine`, with no command line
  in it.** What reads a stream, checks it and decodes it was inside the crate
  of the command line, and whoever wanted the calls of `api` took the
  command line's parser with them. The fifteen modules that do the work are
  `oadec-engine` now, 15 717 lines moved as they stand; `oadec-cli` is the
  arguments, the two streams it hands the engine, the line on the terminal,
  the exit code and the tools that rewrite a stream for a measurement. Three
  things had to be so first. The values an option takes by name are enums of
  the command line, and no type the work takes derives a clap trait. A walk
  tells the watcher of its source how far it has got and draws nothing; the
  line on the terminal is the command line's watcher (`Source::watched`). And
  the engine prints nothing: the 214 lines its modules printed are written
  to a writer the function is handed, which the command line gives stdout
  and stderr. The lock of the fuzz workspace, whose targets call `api` and
  nothing of the command line, named 53 packages and names 36: clap and the
  sixteen it brings are not among them.

  What a command says and writes is what it said and wrote. The help of all
  fifteen commands and the answer to a value that is no value are the same
  to the byte, 45 askings of 45; over the 136 streams of the corpus
  no report and no delivery differs between the binary before and after;
  and of the 200 000 rounds of the campaign of damaged streams no answer
  moved. One thing is not the same: a report written to a pipe that is
  closed ends the command with the error and exit code 2, where printing it
  ended the process in a panic
  (`docs/testing-tools.md`,
  `docs/audit/evidence/engine-round-2026-11/55-the-engine-in-a-crate-of-its-own.json`).

- **The level of the core under each clip gain is a row of `verify
  --decode`.** `verify` and `info` read a stream of the AC-3 family and do
  not listen to it, but for one row: where the JOC payloads carry more than
  one clip gain they said the peak of the core under each
  (`JOC core level:`), which is of the samples, and read such a stream a
  second time, with its samples, to say it. The row is printed now by the
  report whose samples are made, `verify --decode`, and by no other.
  `verify` and `info` read every stream once, and what they say is of the
  stream alone: it no longer moves with the dither. The three streams of the
  corpus that have the row take 68 to 77 per cent of the time under
  `verify`; their reports are shorter by that one line, `verify --decode`
  says what it said, and no verdict and no exit code moves.
  `JOC clip gain:`, which is what the payloads say, stays in all of them
  (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/53-the-core-level-where-the-samples-are-made.json`).

- **The dither is the one Dolby's decoder draws.** Where a mantissa has no
  bits a decoder puts a random value, and the standard leaves the sequence
  to it. oadec drew an even spread within 0,5 from a generator of its own,
  so a decode here and Dolby's decode agreed only as far down as the dither
  of either. Dolby's decoder draws the same values every time, and they were
  read off what it writes, for a stream in which no mantissa has a bit and
  for streams of a library; nothing of it was opened. A generator of 16 bits,
  `x -> x * 47989 + 3`, two draws a value: a triangle within 0,7071, of the
  power the even spread had. A state for each block of a frame and each
  channel, and a second for the coefficients the channel takes from the
  coupling channel. States that go on from frame to frame in an AC-3 stream
  and in a dependent substream, and that every frame of an independent
  E-AC-3 substream seeds anew from the 16 bits before its `auxdatae`. One
  value a block, `sqrt(6)` as large, for a coefficient without bits of a
  channel coded with the adaptive hybrid transform, where six went through
  the transform. oadec draws that now.

  Every decode of an AC-3 or E-AC-3 stream with the dither on changes, the
  channels and the objects made of them: 81 of the 136 streams of the
  corpus, and no verdict and no exit code with them. One line of the
  reports is read off the decoded samples, the level of the core under each
  clip gain (`JOC core level`), and moves in its last digit on the one
  stream of the corpus whose gains it lists. A decode with `--no-dither` is
  the same to the byte, and so is every TrueHD decode.
  Against Dolby's decode, a stream of `oadec-synth` without a bit comes out
  the same to the rounding of a 32-bit float (138 dB); over 45 streams of
  the corpus the band from 12 to 18 kHz stands at 77,2 to 107,8 dB where it
  stood at -3,0 to 31,4; and over the 127 tracks of a library that Dolby's
  decoder gives objects for, the objects stand at 104,2 dB from Dolby's over
  the whole band at the median where they stood at 52,3, at 61,4 in the
  band at 18 kHz where they stood at -2,8, and of 1080 objects none is
  further from Dolby's than it was.

  It does not reach the coupled region of an E-AC-3 stream. The states are
  right there too, but Dolby's decoder has something more in every coupled
  coefficient of an E-AC-3 stream that its decode of an AC-3 stream has not
  and that neither this decoder nor FFmpeg's makes: one source encoded by
  FFmpeg both ways stands at 79 to 92 dB against Dolby's in the coupled
  region as AC-3 and at 7 to 9 as E-AC-3. It was under the dither of two
  decoders until the dither was the same; it is a decorrelation of the
  coupled channels, measured since (the entry under Added). The
  noise of spectral extension is still this decoder's own, and another run
  of it than it was, since the dither no longer draws from its generator: a
  band that a few transients carry stands a few dB elsewhere against
  Dolby's, either way (`docs/eac3.md`,
  `docs/audit/evidence/engine-round-2026-11/51-the-dither-dolbys-decoder-draws.json`).

- **The clip gain is put back where Dolby's decoder puts it back.** A JOC
  payload carries the gain the encoder took off the downmix, and the standard
  gives it a value and no use. oadec multiplied it back where the objects
  left the decoder, in a step when the frame was read. Read off the object
  output of Dolby's decoder on 65 changes of one stream, the gain goes into the
  downmix as the core decodes it, before the objects are made of it, and from
  the gain of the frame before to the gain of the frame in a straight line
  over the first 256 samples of the frame; oadec does that now. The fourteen
  tracks of a library whose gain changes within forty seconds stand at
  126,4 dB from Dolby's in the lowest band of the objects at the median
  where they stood at 49,0, at 58,5 over the whole band where they stood at
  45,0, and their LFE, which is given the gain too, at 139,2 where it stood at
  59,2; no track of the library is under 90 dB in the lowest band where
  fourteen were. What is written for a stream whose gain is 1 throughout is
  the same to the byte (`docs/joc.md`,
  `docs/audit/evidence/engine-round-2026-11/50-the-clip-gain-in-the-downmix.json`).

- **The lowest subband of a phase-shifted channel goes through the operator
  Dolby's decoder applies.** Downmix configurations 3 and 4 hand the surround
  pair over with a 90-degree phase shift that the standard does not describe,
  and in the subband that holds direct current taking it back out is a filter
  across time slots. The decoder carried a turn and a real filter of 37 taps,
  fitted between two readings on three titles. It carries now the 21 complex
  taps that were solved for by least squares on what Dolby's decoder writes
  for fourteen streams of both configurations, the same from every one.
  Over the 127 tracks of a library that Dolby's decoder gives objects for,
  the lowest band of the objects stands at 115,2 dB from Dolby's at the median
  where it stood at 55,9, which is where the LFE of those tracks is (115,9);
  it was more than 10 dB short of the bands above it on 71 tracks and is on
  none; the whole band stands at 53,5 dB against 49,3; and of 1080 objects
  none is further from Dolby's than it was. The objects of every stream of
  those two configurations change: in the lowest band, and above it by 25 dB
  less at 750 Hz and less the further up, since the filter banks reconstruct
  to 78 dB and what a low frequency of the surround pair leaves in the other
  subbands depends on what the lowest one was given. The filter reaches ten
  slots either side, which is the matrix alignment that was measured before
  it: the samples are held back by the filter and the matrices not at all,
  512 samples less of delay inside the decoder and none in what it writes.
  One thing moves with it: where the clip gain of a stream changes, its step
  comes 512 samples later in the objects, nearer to where Dolby's decoder
  has it (`docs/joc.md`,
  `docs/audit/evidence/engine-round-2026-11/49-the-operator-on-the-lowest-subband.json`).

- **The synthesis bank of JOC keeps its history in a ring.** A step of the
  bank moved a history of 1 280 values along by 128 every time slot,
  multiplied half of it by the window into an array of its own and summed
  ten products a sample from ten places. The blocks of the history stay where
  they are now and the place of the newest goes round; the products of a
  block are added to 64 sums as they are made; and the first stage of the
  inverse DFT, which pairs every subband with a zero, is done where the
  values are put. A step takes 63 per cent of the time it took, inside one
  binary, and a delivery of objects (`decode --format damf`, `--format adm`)
  87.1 to 89.3 per cent, on one stream of each kind of JOC stream in the
  corpus. The samples are the same to the last bit, and no byte of any
  delivery of the corpus changes. A reset of a bank, which nothing tested, is
  held to a new bank by a test (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/47-the-synthesis-bank-in-a-ring.json`).
- **The rows of a delivery of objects go through one buffer.** A delivery of
  objects out of JOC (`decode --format damf`, `--format adm`) handed its
  samples from the pipeline to the file one at a time: onto a queue for every
  element, off the queues into a vector made for every row, and from there
  into the bytes of the file. With the writing that was a quarter of the
  command. The rows of a frame are taken into one buffer now, the samples of
  an object go from its bank straight onto its queue, and the writers of the
  two formats put their bytes into buffers that are given their size first.
  A delivery takes 83.5 to 85 per cent of the time it took, on one stream of
  each kind of JOC stream in the corpus, and the object deliveries of TrueHD
  streams, which the writers serve as well, 97 to 99. No byte of any delivery
  of the corpus changes. Two tests are new for what a mutation run found no
  test held in the pipeline: the element an object is written as, and the
  clip gain put back into the objects and the LFE (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/45-the-rows-of-an-object-delivery-in-one-buffer.json`).
- **The filter banks of JOC keep their real and imaginary parts apart.** The
  analysis bank of every coded channel and the synthesis bank of every object
  run an inverse DFT of 128 points a time slot, which was written the way the
  one of the AC-3 transform was. With the real parts in one array and the
  imaginary parts in another, a table of twiddles for every stage and the
  values put straight into their places, a bank takes 58 per cent of the time
  it took, inside one binary, and a delivery of objects (`decode --format
  damf`, `--format adm`) 82 to 83 per cent, on one stream of each kind of JOC
  stream in the corpus. Every operation on every value is what it was: a test
  holds both banks to the clause computed the plain way, bit for bit, and the
  audio of every object delivery of the corpus is the same byte for byte
  (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/44-the-filter-banks-of-joc-real-and-imaginary-apart.json`).
- **The inverse transform of the AC-3 family keeps its real and imaginary
  parts apart.** The transform is 44 to 48 per cent of a decode of this
  family. Its inverse FFT had a complex value for every element, in a slice
  whose length it learned when it ran; it has the real parts in one array
  and the imaginary parts in another now, of a size the compiler knows, with
  a table of twiddles for every stage, and the transform of 1 536 blocks
  takes 0.79 ms where it took 1.50 (`cargo bench -p oadec-bench`, which has
  the transform as a kernel of its own). `decode` to PCM takes 77 to 83 per
  cent of the time it took, on eight streams, and FFmpeg decodes the same
  streams 1.3 to 2.1 times faster than this, where the baseline had it at
  4.7 to 6.8. Every operation on every value is what it was, in the order it
  was: a test holds the transform to the clause computed the plain way, bit
  for bit and to the sign of a zero, and no byte of any delivery of the
  corpus changes (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/43-the-inverse-transform-real-and-imaginary-apart.json`).
- **`verify --decode` of a TrueHD stream runs its scan and its presentations
  side by side.** It scanned the stream and then decoded every presentation
  it carries, one after another on one thread. The scan has a thread of its
  own now and tells the first major sync as soon as it has it
  (`scan::scan_announcing`); the decodes begin then, a thread for each
  presentation, from the access units one more reading of the stream hands
  all of them. The command takes what its widest presentation takes to
  decode: 33 to 55 per cent of the time it took, on ten streams of six to
  sixteen channels (a 16-channel stream of a minute in 0.68 s where it took
  1.69, the longest stream there is in 47 s where it took 128), for the same
  processor time and 23 to 28 MiB where it held 14 to 19. A presentation that
  stops at a fault stops alone, as it did. No report changes over the corpus,
  nor an answer of the campaign (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/42-the-scan-and-the-presentations-side-by-side.json`).
- **A stream of the AC-3 family is read and not listened to.** `verify` and
  `info` of an AC-3 or E-AC-3 stream decoded every frame to samples, and so
  did the check that runs beside `emdf` and `oamd`. One figure of a report is
  of the samples, the level of the core under each clip gain (`JOC core
  level:`), which a report has where the JOC payloads carry more than one
  clip gain: 2 of the 76 streams of the family in the corpus. A decoder can
  now be told that nobody listens (`Options::samples`): it parses every frame
  to its last bit, makes its checks and hands out the same frames in the same
  calls, without their samples and without running the transform. `verify`,
  `info` and that check read so, and where a second clip gain shows, `verify`
  and `info` start over with the samples, so the row is what it was. Inside
  one binary `verify` takes 46 to 59 per cent of the time it takes with the
  samples, on eight streams; against the binary of `main`, `info`, `verify`,
  `emdf` and `oamd` take 46 to 58 per cent of the time they took. The two
  streams that have the row are read twice up to their second clip gain and
  take 110 and 124 per cent. `verify --decode`, which this family took and
  did nothing with, makes the samples of every frame; its report is the
  same. No report and no delivery changes over the corpus, nor an answer of
  the campaign (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/41-a-stream-read-without-listening.json`).
- **The samples of a delivery go into its bytes a channel at a time.** A
  delivery of an AC-3 family stream as 32-bit floats pushed the samples of a
  frame onto a new vector, a sample of every channel at a time, and how fast
  that loop ran depended on what the compiler made of the code around it:
  the change above, which touches no line of it, made a delivery 3.5 to 12.2
  per cent slower when it was first measured. The samples go a channel at a
  time into one buffer of the size of the frame now. Two builds that were a
  tenth apart are within 1.2 per cent of each other, and a delivery to PCM
  takes 96 to 97 per cent of the time it took. The bytes are what they were.
- **A matrix that stands still is not multiplied by its deltas.** A matrix of
  a TrueHD object substream is interpolated over the access unit by a delta
  for every coefficient, and the matrix stage, 44 per cent of the decode of a
  16-channel presentation, summed the samples by both for every matrix of
  every sample. Over six object streams 83 to 100 per cent of the matrices
  applied have deltas that are all zero, and their sum is zero whatever the
  samples are. Leaving it out, the object presentation decodes in 88 to 94 per
  cent of the time and `verify --decode` in 95 to 98, inside one binary that
  can do either; against the binary of `main` the object formats take 84 to 97
  per cent of the time they took. No sample of any presentation of any stream
  of the corpus changes (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/40-a-matrix-that-stands-still.json`).
- **The checksums go eight bytes at a step.** The CRC-16 of an AC-3
  syncframe and the CRC-8 of a TrueHD substream segment went through a byte
  table a byte at a time, every byte waiting for the look-up of the one
  before it: 580 and 790 megabytes a second. They keep eight tables now and
  take eight bytes at a step, and a megabyte takes 0.38 ms where it took
  1.81, and 0.31 where it took 1.33 (`Crc8::update_bytes`,
  `Crc16::update_bytes`; a byte at a time and a bit at a time are what they
  were). Inside one binary that runs the checksums either way, `verify`
  takes 89 to 97 per cent of the time and the widest `decode` 92 to 98, on
  eight streams of both families. Against the binary of `main`, 65 of 88
  commands are faster and 3 are slower, all three the 16-channel
  presentation of one stream, by 3 to 5 per cent: the checks of that stream
  are faster too, and what is slower is the matrix stage, which this change
  does not touch and which the compiler placed differently in this build.
  No report and no delivery changes over the corpus, nor an answer of the
  campaign (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/39-checksums-eight-bytes-at-a-step.json`).
- **The AC-3 decoder no longer does what it has done, or what nobody
  reads.** Timers around its stages showed three things that change no
  sample. The bit allocation of a channel, fixed-point arithmetic of its
  exponents and a handful of parameters, was computed in every block, though
  four times in five the inputs were those of the block before: it is kept
  with what it was computed from and written again while they stay
  (`bitalloc::Allocation`). The record of a block, some twenty vectors that
  `eac3-blocks` prints and `eac3-ecpl-inject` rewrites a frame from, was made
  for every block of every decode: it is made where it is asked for, so
  `frame::Options` has a `block_info` and `Block::info` is an `Option`. And a
  block decoded its coefficients into seven arrays and copied out the
  channels it had: it decodes where it hands them out. `verify` and `decode`
  of AC-3 and E-AC-3 take 74 to 83 per cent of the time they took (5.1 of
  E-AC-3 413 and 439 times faster than real time where it was 322 and 344,
  7.1 218 and 213 where it was 170 and 167), and FFmpeg's lead on the same
  streams is 1.8 to 2.8 times where it was 2.1 to 3.4. No report and no
  delivery changes over the corpus, nor over 320 damaged copies of the
  fixture, nor in what the two inspection commands print and write. One of
  the twenty mutations of the change, the LFE decoded over the last
  full-bandwidth channel, survived every test that runs without media,
  because none looked at the samples of a decoded E-AC-3 stream:
  `the_fixture_decodes_to_the_levels_it_gave` holds the fixture to the level
  and the peak of each of its six channels (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/37-the-ac3-core-kept-and-in-place.json`).
- **The frames of the AC-3 family are read without moving the buffer.** The
  loop every command of the family reads syncframes through kept four
  megabytes of the file in a buffer and moved what was left of them to the
  front at every frame: two megabytes on average, some four gigabytes of
  copying for a minute of audio. It moves a cursor now and gives up what it
  has taken when it fills the buffer again. `verify` and `decode` of AC-3 and
  E-AC-3 take 38 to 66 per cent of the time they took (two channels of AC-3
  802 times faster than real time where it was 313, 7.1 of E-AC-3 170 where
  it was 83), the object formats 84 to 89 per cent, and FFmpeg's lead on the
  same streams is 2.1 to 3.4 times where it was 4.7 to 6.8. The reads of the
  file and the places where bytes are found to be no frame are what they
  were: no report and no delivery changes over the corpus, nor over 320
  damaged copies of the fixture. The loop had no test of its own and no
  mutation; it has three tests, two of which the loop of `main` passes as
  well, and twelve mutations (`docs/performance.md`,
  `docs/audit/evidence/engine-round-2026-11/36-frames-by-a-cursor.json`).
- **One walk over the skip fields of a frame.** Six loops looked for an EMDF
  container there: the pass of `verify`, the count of containers beside it,
  the object decode, the walk of `emdf` and `oamd`, and the two tools that
  rewrite a field of a JOC payload. They differed in how far they stepped
  past a sync word that opens nothing, one byte or two, and in the least
  they took for a candidate, two bytes or four, and in nothing that changes
  what is found: the byte after a sync word is never the first of another,
  and fewer than four bytes hold no container. They are one now,
  `oadec_emdf::container::candidates`, which hands out every place the sync
  word stands with the container that opens there or the reason none does;
  what a place where nothing opens means stays with each command, which
  knows whether a container opened before it. No report and no delivery
  changes. The fuzz target of the container holds the walk to ending, to
  going forward and to handing out containers that are whole in the bytes
  they were found in
  (`docs/audit/evidence/engine-round-2026-11/32-one-walk.json`).
- **An option that does not apply is refused.** `decode` and `compare` took
  every option on every stream and for every output, and did nothing with
  the ones that had nothing to act on: `decode --no-dither` on a TrueHD
  stream wrote the bytes it writes without the option, `decode --loss-report`
  with a WAVE output wrote no report, `decode --fps 25` with an ADM file put
  the rate in no file, `decode --order stream` with a DAMF set changed no
  order, and `compare -p 0` on an E-AC-3 stream compared its one programme.
  A run that reads as having applied an option is taken for the run of that
  option. Each exits 2 now, in a sentence that says where the option
  applies, and writes nothing: the options of the AC-3 decoder
  (`--core-only`, `--no-dither`, `--no-tpnp`, `--ecpl-spec`) on a TrueHD
  stream; the readings of the JOC matrices (`--no-clip-gain`,
  `--flat-quadrature`, `--sparse-as-printed`, `--steep-as-printed`) anywhere
  but the object decode of an E-AC-3 stream; a presentation and
  `--keep-duplicates` on a stream of the AC-3 family; the options of an
  object output with a sample output, those of an ADM file with a DAMF set,
  `--fps` with an ADM file, and `--order` with an object output; in
  `compare`, `--reference-format` on a stream of the AC-3 family and
  `--worst` on a TrueHD one. An option given at its default is refused as one
  given away from it, which is why `--isf`, `--fps`, `--adm-interpolation`,
  `--order` and, in `compare`, `-p` and `--reference-format` have no default
  in the help any more; absent, each is what it was (`error`, 24, `profile`,
  `interchange`, 2, `s32le`). A call of `oadec_engine::api` refuses the same in
  the same words, where the value of an option is away from its default. A
  script that passed one of these to every stream alike has to stop passing
  it where it does not apply (`docs/exit-codes.md`,
  `docs/audit/evidence/engine-round-2026-11/30-option-that-does-not-apply.json`).
- **What a finding is, is a crate of its own.** `Severity`, `Location`,
  `Provenance`, `RuleInfo`, the tally of a pass and the macro that writes a
  catalog of rules lived in `oadec-truehd`, where the first catalog was
  written. They are `oadec-diag` now, which depends on nothing and knows no
  format: a catalog is an enumeration in the crate that reads the format,
  `Tally<R>` counts the findings of any catalog, and `faults` holds every
  catalog to what the TrueHD one was held to, a name used once, a counter
  for one rule, and no rule heavier than its source carries. The TrueHD
  catalog keeps its 47 rules under their names, and the paths that reached
  it reach it still: `oadec_truehd::{RuleId, Tally, Finding, RuleTally,
  Severity, Location, Provenance, RuleInfo}` are the same types. Nothing a
  command prints changes: `oadec rules` in every form is byte for byte what
  it was, and over 125 streams the reports and the deliveries are the same
  (`docs/audit/evidence/engine-round-2026-11/24-diagnostics-crate.json`). The
  catalog of the AC-3 family is written on this next.
- **A command finds, then prints.** Each command was a function that walked
  the stream and printed as it went, so what it had found could only be read
  back out of its output. Each is now a function that hands back a value and
  a method of the value that prints it: the reports of `info`, `verify`,
  `emdf` and `oamd`, the summary of a decode to samples, and what an object
  decode wrote and lost. The command line is those with the printing after.
  The crate denies `clippy::print_stdout` and `clippy::print_stderr`, and a
  function that prints carries an `allow` that says so, so that printing
  cannot come back into a function that computes without a line that owns
  up to it; and every type a call takes or hands back can be named from
  outside (`unnameable_types`). Nothing a command prints or writes changes.
  The transcripts hold, text and JSON, and over 125 streams the binary
  before and the binary after give the same exit codes, the same four
  reports line for line and field for field, the same lines beside every
  delivery and the same 103 GB of delivered bytes, at the same speed
  (`docs/audit/evidence/engine-round-2026-11/20-reports-and-calls.json`).
- **The comparison of two binaries reads every report, and the transcripts
  hold every report as text.** `tools/old_new.py` ran `verify` as text and as
  JSON and `info --json`. It did not run `emdf` or `oamd` at all, nor read the
  text of `info`, nor what a decode prints beside the bytes it writes; and
  the transcripts held `emdf`, `oamd` and `verify --decode` as JSON alone. So
  a change that moved a line of those texts would have passed both, on the
  fixtures and on the corpus: a copy of this decoder with one label changed
  in each of the two metadata reports was "0 changed" to the tool. The tool
  now runs the four reports as text and with `--json` and names every line,
  on stdout or stderr, that the old binary printed and the new one does not
  print in the same place, and does the same with what each delivery
  printed; its summary counts the lines and fields each command compared.
  The changed copy is "10 of 10 changed" to it. The transcripts record the
  text of `emdf`, `oamd` and `verify --decode`, and the deliveries they left
  out: a WAVE file, the samples of an AC-3 family stream and of its core, and
  an ADM file. That is 786 lines more, recorded from a binary whose sources
  are untouched, and none changed. The tool compares a WAVE file of every
  stream too. One sentence of `17-input-sources-old-new.json` said the
  comparison had run `emdf --json` and `oamd --json`; it had not, and the
  sentence now says what ran. The binaries either side of the two changes
  merged on the word of the tool as it was were compared again with the tool
  as it is, and nothing differs
  (`docs/audit/evidence/engine-round-2026-11/19-reports-compared.json`).
- **A "reuse" after a "none" keeps "none".** The two bits a block sends of a
  channel's delta bit allocation say new segments, none, or "reuse previous
  state" (table 4.11). After a "none" the pseudo code of clause 6.2.2.6 can
  be read to apply the segments sent before it again, and this decoder did,
  as FFmpeg's does. Dolby's decoder keeps the state, which after a "none" is
  none: of the frames written to ask it, it decodes the ones laid out that
  way and none of the ones laid out the other. This decoder does the same
  now, and the two probes change places: it gives the samples of
  `probe-ac3-reuse-after-none-kept` and no longer reads
  `probe-ac3-reuse-after-none`. No stream examined has the sequence, none of
  them applying a delta at all, and over 125 streams the binary before and
  the binary after give the same exit codes, the same reports of `verify`
  and `info` and the same 90.6 GB of delivered bytes
  (`docs/audit/evidence/engine-round-2026-11/18-reuse-keeps-none.json`).
- **A command reads its stream from a source: a file, or bytes in memory.**
  Every function that read the input took a path and opened it itself, so a
  stream that was already in memory had no way in but a temporary file or a
  child process. `oadec_engine::source::Source` is a file or bytes in memory,
  and opens at its beginning as often as it is asked, which a command needs:
  it looks at the first bytes to tell the codecs apart, runs the checks of
  `verify` beside its own pass, and `verify --decode` decodes after it
  scans. The readers and the commands over them take one, and the dispatcher
  makes one of the file a command names; messages and reports name it as
  they named the path. The checks that run beside a command on a thread of
  their own are held by a value that stops the thread and waits for it when
  it is dropped: a command that ended early on an error of its own used to
  leave that thread running, which only the end of the process made
  harmless. Nothing a command prints or writes changes. The transcripts
  hold, and over 125 streams the binary before and the binary after give the
  same exit codes, the same reports and the same 90.6 GB of delivered bytes,
  at the same speed
  (`docs/audit/evidence/engine-round-2026-11/17-input-sources-old-new.json`).
- **A matrix of a `0x31EB` substream that sends a bypassed bit is not cut to
  the quantiser step either.** The entry under this one changed a `0x31EA`
  substream and left the other two kinds, which could not be put to Dolby's
  decoder. A `0x31EB` substream now has been, by streams of two substreams
  written to ask: Dolby's decoder gives `sum + bit` on every one of 960
  samples of each of two streams, with dither in the matrix and without, from
  two of its front ends, where FFmpeg's decoder and `truehdd` cut. No real
  stream has such a matrix, none of 63,138 with a bypassed bit in force in
  the second substreams of 48 streams, and over the corpus the old and the
  new binary write the same bytes. A `0x31EC` substream is still cut: the
  writer writes none to ask with
  (`docs/audit/evidence/engine-round-2026-11/15-synthetic-substreams.json`).
- **A matrix that sends a bypassed bit is no longer cut to the quantiser
  step.** For a `0x31EA` substream, `(sum & mask) + bit` becomes `sum + bit`
  when the matrix has `lsb_bypass_used`: that is what Dolby's decoder gives,
  every sample of the streams written to ask it, from two of its front ends,
  where FFmpeg's decoder and `truehdd` cut. No real stream has a matrix with
  both a bypassed bit and a step on its channel, none of 242.8 million in
  force in the blocks of 55 streams, and over the corpus the old and the new
  binary write the same bytes. `0x31EB` and `0x31EC` substreams, which could
  not be put to Dolby's decoder, are read as before
  (`docs/audit/evidence/engine-round-2026-11/13-bypass-uncut.json`).
- **One piece of code closes a rewritten frame with its CRC.** The three
  commands that rewrite an E-AC-3 frame (`eac3-ecpl-inject` and the two that
  relabel a JOC field) each carried a copy of the CRC; they call
  `oadec_eac3::repair::fix_crcs` now.
- **The media suite no longer asserts a speed.** One test failed when
  `verify` of a whole film read less than a hundred times faster than real
  time, which it did whenever something else was using the disk: a
  conformance test that said nothing about conformance. The speed is held by
  `tools/bench.py --verify-floor`, on a stream read into the cache first.
- **The real-media suite runs again: 28 of 28 tests pass.** Its clips went with
  the old work directory, so 23 tests failed on missing files. The clips were
  rebuilt from the library they were first cut from, and every hash and size
  the repository records matches. Three sources are gone, so three tests use
  substitutes, and the Dolby-encoded clips were re-authored by their recorded
  recipes (evidence 11).
- **The media regression runs every step again.** `tools/media_regression.sh`
  also reads three TrueHD gates, the JOC object gate and two corruption
  replays, and their inputs had gone with the old work directory too. Dolby's
  object dumps were made again with the Reference Player. The TrueHD fuzz
  input was found again: the five access units its recorded rows name all
  start in title-137's first 400,000 bytes and in no other title's. The JOC object
  gate now measures five of the six titles the audit measured, title-056's
  source being gone, and four of them give the audit's figures to the
  last printed digit. Every step passes. The ADM step is skipped without its
  Python environment; CI runs the same stage on every pull request
  (evidence 12).
- **The toolchain is pinned, at Rust 1.99.1.** CI and the release workflow
  took whatever `stable` was on the day, so a new lint or a change in
  generated code could arrive with an unrelated commit, and `rust-version`
  named a compiler no job ran. `rust-toolchain.toml` names the toolchain now,
  the workflows install what it names, and `rust-version` follows it; raising
  it is a pull request of its own. The locked dependencies are updated with
  it, seventeen patch releases, and the lock of the ADM audit harness. Over
  125 streams the binary before and the binary after give the same exit
  codes, the same reports and the same 90.6 GB of delivered bytes
  (`docs/audit/evidence/engine-round-2026-11/01-toolchain-and-lock-old-new.json`).
- **The command line is a library with a binary in front of it.** The crate
  was `main.rs` and its modules, so nothing outside a child process could
  reach a pipeline, a verdict or the format detection: not a fuzz target, not
  a benchmark, not a test of two commands against each other. The modules
  move under `src/lib.rs` and `main.rs` hands its arguments to
  `oadec_cli::run`, which is all the library offers for now. No code moved
  between modules. The transcripts hold, and over 125 streams the binary
  before and the binary after give the same exit codes, the same reports and
  the same 90.6 GB of delivered bytes
  (`docs/audit/evidence/engine-round-2026-11/03-lib-and-bin-old-new.json`).

### Fixed

- **The last samples of the objects came without the clip gain.** What the
  filter banks still hold when the last frame is in, some 1 200 samples of
  every object, was written without the gain of the stream: the gain was put
  on frame by frame where the objects left the decoder, and the tail leaves
  it after the last frame. It is in the downmix the tail is made of now.

- **A test that an earlier run of the suite could fail.** A test of the
  command line makes its files in a directory under the temporary directory
  named by the number of its process, and a test that fails leaves the
  directory where it was. The system hands a process number out again, so a
  test could be given a directory with the files of another run in it, and
  the tests that count what a refused command wrote counted those: one such
  failure in the checks of a change, on a machine where passes over the
  mutations, which are tests failed on purpose, had left 178 such
  directories. The directory a test is given is emptied first now. Three
  tests that never removed theirs do, and `tools/mutants.py` gives the suite
  a temporary directory of its own under `target`, emptied before every run
  of it and when the pass is over, so that a pass leaves nothing behind.
- **A test that two runs of the suite at once could fail.** The test of the
  demultiplexer that splits a run of access units wrote its two files into
  the temporary directory under the same names whichever process ran it, and
  a second run of the suite on the same machine could write over them in
  between: 6 failures in 1 440 runs of that test, twenty-four at once. The
  files have the number of the process in their names now, as those of
  every other test of the crate do: none in 4 320.
- **What the document said of the compiled transform had been read from the
  wrong code.** `docs/performance.md` said that the inverse transform of the
  AC-3 family is compiled to instructions that take one number at a time
  whether its real and imaginary parts are apart or not, and that why the
  parts apart are worth what they are was not known; two comments in the
  code said the same. It had read the assembly the decoder crate is compiled
  to by itself, which under link-time optimisation is the code before the
  linker has optimised it. In the linked binary the stages as they were take
  one butterfly at a time. Over complex values, with a table of twiddles for
  every stage, they take two at a time, with ten instructions that only move
  numbers between the halves of a register for the ten that compute. With
  the parts apart they take two with nothing to move, and the stages of the
  64-point transform of the command are 400 packed instructions and no
  scalar one. The inverse DFT of the JOC filter banks is the same: scalar as
  it was, packed with the parts apart. No code changes
  (`docs/performance.md`, `docs/audit/evidence/engine-round-2026-11/46-what-the-compiler-makes-of-the-parts-apart.json`).
- **The kernel figures of the performance baseline were of two kinds of
  core.** `cargo bench -p oadec-bench` runs in one process, and on a
  processor with fast and slow cores the system moves its thread to a slow
  one some seconds in. The table of `docs/performance.md` was one such run:
  its first four kernels were timed on a fast core and the other six on a
  slow one, at 1.6 to 2.1 times what they take, with nothing in the run to
  say so. The 12-channel TrueHD presentation takes 17 ms and not 33, the two
  JOC filter banks 18 and 19 microseconds and not 37 and 39, and the
  sentence that had the filter banks account for all of the object path was
  wrong: they are a third to a little over a half of it. The table is
  measured again bound to the fast cores, with the build of the baseline
  measured three ways beside it. The figures of whole commands
  (`tools/bench.py`) are not affected: five commands of a quarter of a
  second to three seconds took the same time not bound as bound to the fast
  cores (`docs/audit/evidence/engine-round-2026-11/38-kernels-on-cores-of-one-kind.json`).
- **The summary of `sync.reserved_bits` named three of the four fields the
  rule files.** `oadec rules` and `docs/conformance-rules.md` left out the
  two low bits of `substream_info`. They name them now, with the bits of
  `flags`.
- **A reserved bit that differed between two major syncs was a change of
  configuration, and one stopped the decode.** A parser ignores a reserved
  field, the description says. `verify` compared `format_info`,
  `extended_substream_info` and `substream_info` whole against the first
  major sync, their reserved bits with them, and the decoder compared
  `substream_info` whole against the configuration in force. A stream whose
  first major sync has one such bit set and whose next has not exited 7 from
  `verify`, and with the bit in `substream_info` the decode stopped at the
  second major sync. No stream of the corpus or the library is such a
  stream; nine copies of the fixture are, one for each reserved field, and
  the Dolby decoder and FFmpeg play all nine as they play the fixture. The
  layout of the presentations is compared without its reserved bits now, by
  the decoder, the parser state and `verify`, and the nine decode to the
  samples of the fixture. The byte of an FBB major sync is compared whole, as
  it was (`docs/audit/evidence/engine-round-2026-11/34-reserved-bits.json`).
- **`tools/mutants.py` took a mutation that does not build for one that was
  caught.** A mutation the compiler refuses fails the run before a test has
  run, and that the run failed was all the tool looked at: one of the
  mutations written for the five rules above was caught that way, by no
  test. Such a mutation is reported as `NO BUILD` and fails the run, as one
  that survives does; the one that showed it is written so that it builds,
  and a test catches it.
- **A pre-noise correction was one block early, and faded along a straight
  line.** Transient pre-noise processing counts the transient from "the first
  decoded PCM sample contained in the audio frame". oadec counted from the
  first sample it hands out for the frame, which at the head of a stream is
  the half block the first transform fades in over. A Dolby decoder drops
  that half block; its frames begin one block later in the same samples, and
  so does the count. Every correction therefore ended 256 samples before the
  place the Dolby decoders end it: the block before the transient, where the
  pre-noise is loudest, was left as it was, and a block of sound before the
  pre-noise was written over. The two fades were straight lines, chosen by a
  measurement the misplacement had spoiled; the Dolby decoders use raised
  cosines. Both were read off two Dolby decodes of a stream whose transients
  are known, to the sample (`tools/tpnp_fit.py`). Over the corrected samples
  of five streams (one of Dolby's encoder, two of another, two cut from
  films) the decode is now 22 to 36 dB below the Dolby decode, where it was
  3 to 6; counted over the samples the tool
  changes, a stream of Dolby's own encoder is 20,9 dB closer to the Dolby
  decode with the tool than without, where it was 3,0. A stream that codes a
  transient decodes differently in the samples of its corrections, and no
  other sample of any stream changes. `docs/eac3.md` says what it said before
  and why that was wrong
  (`docs/audit/evidence/engine-round-2026-11/29-pre-noise-one-block-later.json`).
- **Enhanced coupling from its lowest sub-band could not be read.** With
  `ecplbegf` 0 the coupling channel begins at band 13 of the masking model and
  the channels coupled into it end there, and the excitation function does two
  things the pseudo-code of clause 6.2.2.4 does not print: the coupling
  channel has the low-frequency compensation while its bands are below 22,
  and the last band of a channel looks at no band after it, as the clause
  says of the LFE channel alone. oadec had the clause as printed, the bit
  allocation came out a bit wrong in some blocks, and the frame was lost: on
  four streams of an encoder that couples this way at 64 kbit/s, 12 to 52
  per cent of the frames ended in a mantissa code that does not exist, 870
  of 2 879, and `verify` exited 7 on streams the Dolby decoder reads whole.
  All 2 879 decode now, and below 1,2 kHz, where each channel codes its own
  bins, a median frame of the streams that carry no transient is within
  89 dB of the Dolby decode. Nothing made here had ever begun enhanced
  coupling that low (`eac3-ecpl-inject` keeps the start of the coupling it
  rewrites, bin 37 or later), and no stream of the corpus or of a library
  uses the tool at all, so no other stream decodes differently: 125 streams
  compared, none changed. Two blocks of those streams are unit tests, with
  four mutations; `tools/band_compare.py` compares two decodes region by
  region
  (`docs/audit/evidence/engine-round-2026-11/28-coupling-from-the-lowest-band.json`).
- **A second repair of a stream's checksums still reported a change.** A
  restart header that runs into the two bytes that close its segment has its
  CRC in bits the trailer is written over. `oadec_truehd::Repairer` wrote
  both, the second over the first: the bytes settled, and every further
  repair wrote the CRC again, wrote the trailer back over it and reported one
  of each. Those bytes are the trailer's now, and the CRC of such a header is
  left alone. libFuzzer found it in ninety seconds, in a unit no test had:
  the first segment of a fixture cut to nine words. A test cuts the first
  segment of every fixture unit to every length and repairs each twice, 1 175
  units, and the input the fuzzer found is kept and put to its target again
  with every `cargo test`. No command that reads a stream uses the repair,
  and on a sound stream it changes no byte, as before
  (`docs/audit/evidence/engine-round-2026-11/25-a-second-repair.json`).
- **`verify` and `oamd` called a stream clean that an object decode exited 7
  on.** An object output puts every Object Audio Metadata payload on a
  timeline, which refuses one without an object element and one that
  describes other beds or another number of objects than the first payload
  did, and counts each refusal against what it delivers. `verify` parsed the
  payloads and never asked that question, so `decode --format damf` exited 7
  on a stream `verify` and `oamd` called clean, saying as it did that
  `oadec verify` reports the same faults. They make the same refusals now,
  through the check the timeline itself makes: on a TrueHD stream it is the
  rule `evo.oamd_unusable`, an error, and on an E-AC-3 stream the counter
  `oamd_unusable` of the report, which fails the verdict of `verify`, of
  `emdf` and `oamd`, and of every decode. No stream of the corpus has such a
  payload: 0 in 261 064 payloads of 64 streams
  (`docs/audit/evidence/engine-round-2026-11/22-verdict-parity.json`).
- **`info` said a stream held no major sync where it held one it could not
  read.** A major sync whose fields do not parse printed "No major sync
  found: not a Dolby TrueHD stream" at exit 0, while `verify` counted the
  access units of the same file and named the field. `info` names it too.
- **The comparison of two binaries counted a stream that was gone as an
  agreement.** Two binaries that are both told of a file that is not there
  print the same refusal and exit alike, so `tools/old_new.py` took such a
  stream for one more that had not changed: a comparison reading its fixtures
  from a checkout that was removed under it would have ended on "0 changed".
  The tool looks at every stream before its first command and after its last
  now, and one that was not there, or that was another size or written at
  another time by the end, is a change of its own. With ten of thirty streams
  deleted under it and ten more grown by a byte, the tool as it was exited 0
  and the tool as it is names all twenty
  (`docs/audit/evidence/engine-round-2026-11/23-a-stream-that-is-gone.json`).
- **The media regression failed its ADM step in a checkout that had never
  built the writer harness.** The step runs a Cargo project of its own and
  the script did not build it, so the missing binary read as a result of the
  step. It is built as a step of its own now.
- **The search for sync locked onto the unit it had just refused.** A major
  sync sits four bytes into its access unit. When the TrueHD extractor refused
  a unit that carries one, for a header or a directory that fails its parity,
  it searched for sync from the next byte and met that unit's own major sync
  three bytes on. The major sync verifies, so the extractor locked onto it
  there, a byte late, read a header out of the middle of the real one, lost
  sync and did the same for each of the four bytes. `verify` reported one loss
  of sync as five. Worse, a header read from the wrong place sometimes passes
  its parity: the extractor then handed out a unit of whatever length those
  bytes claim, or waited for more bytes than the stream had left and called
  the rest of the stream trailing bytes. Of 1,536 copies of four fixtures with
  one bit flipped in the header or the directory of a major-sync unit, the
  old binary reports four or five losses of sync in 1,330, hands out a unit
  its own report counts as broken in 205 and gives up units the new one
  delivers in 125. The search now locks only onto a major sync whose unit
  starts where the search does or later
  (`docs/audit/evidence/engine-round-2026-11/04-extractor-search-for-sync.json`).
- **A major sync that fails its CRC was counted twice.** For the same reason:
  the unit was refused where the stream was locked, which counted the
  failure, and the search for sync met the same major sync again and counted
  it again. `verify` said "2 major syncs with a failed CRC-16" of one flipped
  bit, in all 4,800 copies that flip a bit under the CRC of a major sync. The
  other format's sync pattern in a refused unit was counted twice the same
  way. The search is now the one place that counts what it passes.
- **Whether a unit says sync was found again at it depended on how the stream
  was read.** `Unit::resynced` was set by the call that found sync, so a unit
  that had not all arrived by then was handed out a call later without it:
  the same stream gave other units read from a pipe than read at once. No
  command reads the flag, so no report changed. The seeded fuzz run that
  holds a stream read whole against the same stream read in pieces found it,
  and found the two above with it.
- **`eac3-ecpl-inject` wrote coordinate flags the standard implies.** After a
  block that switches coupling off, every channel's next coupling coordinates
  are first again (clause E.1.2.4) and carry no flags. The injector kept its
  own record of the earlier blocks and wrote the flags anyway, so a frame that
  turns coupling off and on again came out shifted. The decoder rightly
  refused that frame. Found on a rebuilt test clip; a unit test now holds the
  frame's pattern.
- **Three media tests could pass without testing anything.** A missing clip
  made the branch test return early. A missing reference made the title-137 test skip
  its comparison with truehdd. The fuzz replay cut its clip mid-frame, so every
  trial exited 7 whatever the flip. They now require their material, and the
  replay first checks that its whole-frame prefix decodes clean.
- **The corruption replays could not see a silent accept.** The regression's
  two campaigns had the same fault as that test: their recorded cuts end
  inside a frame, and since a cut tail counts as an integrity fault, every
  trial exited 7 whatever the flip. `tools/replay_fuzz.py` now runs each
  command on the unflipped stream first and exits 3 without judging when one
  reports anything, and the regression gives it the cuts made clean. The JOC
  campaign keeps its 120 recorded sites, and the 99 the audit found silent are
  the 99 a CRC failure now reports.
- **Delta bit allocation was named where nothing applies it.** The coverage
  named the tool whenever a block carried `deltbaie`. But an encoder can send
  the fields with every channel set to "perform no delta", and every library
  track that sends them does: 221 of 1 345 in their first minute, a segment in
  none, and Dolby's own AC-3 encoder the same. Five corpus streams carry the
  fields, and a decoder that left the segments out decoded them to identical
  samples, so a check on the coverage would have passed with the tool broken.
  The coverage now names it where a segment reaches the masking curve, and a
  unit test holds the segments to clause 6.2.2.6 (evidence 13).
- **`tools/sweep.py` stopped at a file name outside the console code page.** On
  Windows it decoded its children's output with that code page, so such a name
  killed the reader thread and the sweep ended in a `TypeError`. A track title
  outside it would have left the file out without a word. It reads UTF-8 now.
- **The mutation run could pass over a mutation it never applied.**
  `tools/mutants.py` printed SKIP for a mutation whose text was no longer in
  its file and ended 0 whatever survived, so code that moved took its
  mutations out of the run without a word. The text of every mutation is now
  looked for before any test runs and a missing one ends the run; the exit
  code carries the verdict, with the one mutation that survives on purpose
  named with its reason; and CI checks on every pull request that each
  mutation still finds its text (evidence 02 of `engine-round-2026-11`).

## [0.8.0] - 2026-11-10

### Added

- **DVD-Audio (MLP, the FBB syntax).** A stream oadec used to refuse by name
  (exit 2) is read, verified and decoded: the 28-byte major sync, two channel
  groups with their word lengths and rates, the 21 channel assignments in
  stream order, at most two substreams on 0x31EA. `info` names the format and
  the assignment, `verify` and the disc rows hold it to DVD-Audio's bounds,
  and `decode` takes its widest presentation when none is named. The 96 kHz
  six-channel stream Meridian's own encoder wrote decodes identical to FFmpeg
  on every channel, five of them identical to their source files over 30
  seconds; FFmpeg's FATE sample and four FFmpeg-written fixtures in the
  repository are identical too. A stream whose second group runs at another
  rate is still refused, by name.

- **A damaged TrueHD access unit is silence in its place.** A decode used to
  stop at a unit it could not read (exit 2), and a stretch of the file the
  extractor passed over left the output shorter, everything after it early.
  Now an unreadable unit, or one whose segment fails its own check, is a unit
  of silence; the substream it damaged is silent until its next restart
  header, exactly the damage region `verify` reports; and a damaged stretch is
  filled with the silence it took, measured on the output clock where the
  bytes skipped agree with it. Everything else decodes as before, sample for
  sample and in place. The run says what it concealed and exits 7;
  `--on-error stop` keeps the old behaviour. On a real damaged stretch Dolby's
  own decoder repeats the last good unit and comes out one unit early.

- **Every check `verify` makes on TrueHD is a named rule** (`sync.crc`,
  `segment.parity`, `timing.invalid_branch` ...) with a default severity and the
  source it rests on: a clause of a public specification, a measurement in the
  repository, or another implementation. `oadec rules` lists them and explains
  one; `docs/conformance-rules.md` is the catalog rendered, and tests hold the
  catalog to its own policy (a rule only another implementation states cannot
  fail a stream by default) and the document to the catalog.
- **A finding says where it is**: access unit, byte offset and, for a segment that
  does not parse, the bit the reader stopped at; the substream; and the time.
  `verify` lists the findings of each rule (`--max-per-rule`, default 20) and a
  per-rule summary before the verdict; `verify --json` carries them under
  `diagnostics`. Every counter `verify --json` has always reported is a rule
  whose findings add up to it, which a test checks on five kinds of damage.
- **Damage regions**: which stretch of the programme each fault leaves
  untrustworthy, which presentations it reaches, and the first access unit where
  the stream is clean again. A substream is untrustworthy until its own next
  restart header; a test decodes a damaged and an undamaged copy and finds the
  differences exactly inside the region, and none in a presentation outside it.
  On a full title with real damage the regions end at its seamless branches.
- `verify --fail-on <info|warning|error|fatal>` sets the threshold of the
  verdict. The default, `error`, is the verdict `verify` has always given. The
  rule options are refused on E-AC-3, which has no catalog yet.
- `oadec au FILE --index N` prints one access unit field by field, with where
  each part sits: the place a finding points to, opened up.
- **New TrueHD rules from Dolby's public description**, each counted over 52 real
  streams first (27.8 million access units, six of them heads of encoder-written
  deliveries) and found nowhere: major syncs more than 128 units apart, or fewer
  than eight apart other than where a bitstream opens (section 2.5; the clip a
  branch joins opens with two in a row, which a first reading took for a fault
  30 times); a minor sync whose directory begins with `0xF872` (4.5); more blocks
  in a segment than its restart sync word allows (4.6); a termination word that
  claims a whole unit of added samples (4.6); restart headers of one unit that
  disagree on `output_timing` (2.7); object metadata that describes another
  programme than the major sync. These warn. Two describe bytes nothing accounts
  for and fail the stream: an Evolution frame longer than its container's syntax
  (the rule E-AC-3 EMDF containers are already held to) and bytes after the extra
  data inside a unit.
- **What the metadata containers declare about their protection**: the key
  identifier, the container version and the lengths of the two protection words,
  counted under `extra.protection` in `verify --json` and `info --json`, under
  `protection` in `emdf --json` (TrueHD and E-AC-3), and on one line of `info`. A
  primary length coded `00`, which ETSI TS 102 366 reserves, is reported
  (`evo.protection_reserved`). The words themselves are not checked: how they are
  computed is implementation dependent (clause H.2.2.4.3) and the key is not
  public. Measured: all 696 673 Evolution frames of 44 TrueHD streams name key 0
  with an 8-bit word, on both sides of the split between the titles Dolby's
  object path opens and the ones it refuses, so the refusal does not follow the
  key or the length of the word; E-AC-3 containers name key 0 in 13 heads and key
  1 in 20.

- **The decoder buffer, modelled and checked against Dolby's encoder.** `verify`
  models the TrueHD decoder buffer of Dolby's high-level description (section
  2.7) and reports its peaks: the longest delay through it, the deepest each
  substream and each decoder fills it against what they may, the fastest
  delivery and where. What the description leaves open was measured against the
  verification report Dolby's own TrueHD encoder prints: on twelve encodes (48
  and 96 kHz, one to four substreams, objects, white noise up to 17.4 Mbit/s)
  every figure of the report comes out the same, the unit each peak is first
  reached at included. The bounds are
  warnings: delay over 75 ms or under one frame, a substream over 15 000 bytes a
  channel, the stream over the 120 000 bytes every decoder has, delivery over the
  declared peak or over 18 Mbit/s. On real material they fire only where the
  stream is already damaged. `verify --trace-fifo FILE` writes, per unit, what it
  puts into the buffer and when. `tools/fifo_oracle.py` repeats the comparison.
- **Whether a stream fits a disc.** `verify` says, for Blu-ray, HD DVD and
  DVD-Audio, whether the TrueHD stream could go on the disc as it is, and for a
  no the reason and the source of the bound: the BDA white paper's figure for
  Blu-ray (48, 96 or 192 kHz, six channels at 192 kHz), Dolby's description for
  which syntax goes on which disc, Dolby's encoder for HD DVD's two channels at
  176.4 and 192 kHz, and the delivery bounds for both film discs. What no
  public source gives, HD DVD's rates, is `unjudged`. On twelve encodes the
  rows match the stream validity table of Dolby's encoder; every undamaged
  Blu-ray stream of the corpus fits. `verify --require-disc bd` makes the fit
  part of the verdict (`disc.required`, exit 7).

### Changed

- `verify --decode` counts what `decode` counts against its verdict and it did
  not: samples that need more bits than `max_bits` allows, and samples beyond 24
  bits. Over the encoder-written heads, the clips and the fixture neither occurs.
- The verdict `decode`, `compare`, `emdf` and `oamd` take from the checks of
  `verify` now includes the rules without a counter that fail a stream by
  default, so the two new errors fail every delivery as they fail `verify`.
- Findings of an `info` rule are counted in the text summary and listed only
  under `--fail-on info`.

### Fixed

- **The DVD-Audio sync pattern inside a damaged TrueHD stream no longer ends the
  run.** The extractor and the framing took either sync pattern for a major sync
  and refused the DVD-Audio (FBB) one outright, so four bytes in the wrong place
  of a damaged unit made every command exit 2 with no report. Once a stream is
  locked only its own pattern opens a major sync; the unit fails its parity, the
  stream resyncs, and the run reports the damage and exits 7. A DVD-Audio stream
  is still refused by name, now only when its major sync verifies (an FBB major
  sync is 28 bytes with the FBA CRC-16 over the first 26, measured on three
  DVD-Audio streams). On 43 real TrueHD streams every exit code, JSON field, text
  line and decoded byte is unchanged.
- `info --json` wrote the declared substream count under `substreams`, the key of
  the pass's per-substream statistics, so they were missing from every report; they
  are kept under `substream_stats`. `verify --json` and `info --json` also report
  `foreign_syncs`, the DVD-Audio patterns passed over.

## [0.7.0] - 2026-11-09

### Added

- **`decode --warp-mode` names a warp mode in a DAMF set or ADM file**: `stream`
  takes what the stream declares, or a mode can be given, which a TrueHD stream
  needs because it declares none. An output that names none is encoded as warping
  by Dolby's encoders, and 78 of 130 E-AC-3 Atmos streams in the library declare
  normal. Without the flag the output is what it was, byte for byte.
- `oamd --json` reports the warp modes, the global trim modes, every trim
  configuration not at its default, per-object trim disables, alternate object
  data and `bed_chan_distribute`.
- **`emdf` reads the programme loudness and programme information payloads**
  (TS 102 366 clauses H.3.1 and H.3.2), which every E-AC-3 Atmos stream carries and
  no output of oadec does. The second is the only place a stream names its DRC
  profile, which a second encode otherwise changes to `film_light`. They enter no
  verdict.
- `tools/metadata_census.py` counts which programme metadata the streams of a
  library carry; `tools/damf_key_probe.py` asks Dolby's encoders which keys of a
  DAMF set they read; `tools/warp_roundtrip.py` takes real streams through the
  chain and renders the result. `tools/mutants.py --only` selects mutations.

### Fixed

- **Extended position precision went to the wrong axes.** `ext_prec_pos_presence`
  was read with x at the top bit; x is bit 0. On the one stream in 144 that carries
  it, 1 762 of 4 052 positions landed outside the room and z moved with eight times
  the jitter. It now agrees with `truehdd` on all 4 097 events of that head.
- **Discs that decode perfectly exited 7.** Seven of 144 TrueHD Atmos titles open
  with an OAMD payload whose last element declares more bytes than the payload
  holds. Since 0.4.0 this was reported as a payload cut short, and that reading was
  wrong: the element ends less than a byte of zero fill before the end of the payload,
  so it is the size that is stale. It is now read and reported, and `verify`, `oamd` and
  `decode` exit 0, with the first events of the programme where they were missing. A
  last element past the payload whose bits run out, that more than fill follows, or
  whose id has no syntax is refused as before.
- **The loss ledger had the default warp mode backwards.** It took normal for the
  default, so it reported warping, which survives the trip, and said nothing about
  normal, which does not. It now compares a stream's mode with what the output
  reads as, and files the loss under approximations.

### Changed

- **The published tree describes the measurements, not the machine or the copies
  they were made on.** A source film is named by its title and year instead of
  the file name of the copy that was read, a source is described by its kind --
  disc or streaming -- the work directory and the source folders have neutral
  names, a path under a home directory is written relative to `%USERPROFILE%`,
  and captured Dolby tool output leaves out the licence banner printed at
  start-up. The ADM audit's immutability rule
  states this as its second exception for publication; measured hashes, findings,
  exit codes and the keys the byte-identity gate reads are unchanged.
- **The published tree leaves out more of the machine.** What describes the
  hardware a run was made on, its operating system build, its load, memory and
  free disk space is not recorded; a path has no drive letter and a Dolby
  installation is named without its location; a clip is named by its title and its
  kind of source, and a file name does not say the language of a dub. The ADM
  audit's immutability rule states this as its third exception; measured hashes,
  findings and exit codes are unchanged.
- `tools/capture_dolby_help.py` leaves the licence banner and the home directory
  out of what it records, so a recapture cannot put them back, and
  `tools/extract_corpus.py` finds the seamless-branching title under the user's
  own profile.

## [0.6.2] - 2026-09-19

### Fixed

- **Every clean decode says `done`, and no other decode does.** The word was
  added to the TrueHD PCM and WAVE path alone, and its test used `--format pcm`;
  the DAMF and ADM writers and both E-AC-3 paths went through their own code and
  never said it -- and a whole film to DAMF for the Dolby encoder is the run it
  was asked for. Worse, the PCM path printed it straight after its summary,
  before the checks `verify` performs beside the decode were joined, so a decode
  that wrote its samples and then found the stream faulty said `done` and, a line
  later, that its output was not trustworthy. It is said once now, where every
  decode path's verdict becomes an exit code, and only when that verdict is clean.
  The fuzz campaign counts a trial as silent when it exits 0 and says nothing
  about integrity, and a bare `done` is not integrity, so a silent accept stays
  silent.

## [0.6.1] - 2026-09-18

### Fixed

- **A seamless branch is judged against the access unit just before it.** The
  timing model measured the advance only at restart headers, which come about
  once every 128 access units, and carried that value unchanged through every
  unit in between. In a variable-rate stream the buffer fills and drains across
  those units, so a branch was judged against an advance up to 128 units old.
  Where the stale value happened to be small, an ordinary fall in the advance
  read as a rise, the branch was called invalid, and the lossless check words
  across it -- meaningless at a splice, and skipped at every branch recognised
  as one -- were evaluated and failed in every substream. Reported on a library
  TrueHD track with eight seamless branches, all valid to `truehdd`,
  two of them rejected here, judged against advances of 376 and 14 where the
  buffer stood near 1 800. The advance is carried forward unit by unit now, and
  the file is clean. The decoded samples were right all along and are unchanged
  -- a decode before and after is byte-identical -- only the verdict and the
  exit code were wrong. Across all 282 TrueHD inputs of the work directory,
  three changed, all from an invalid branch to a valid one and all confirmed by
  `truehdd`; none moved the other way. No test could see this before: every
  fixture advanced both clocks by exactly one access unit, so the advance never
  changed and the stale value always equalled the true one. The new test uses a
  variable-rate stream, and fails without the fix.

## [0.6.0] - 2026-09-17

### Added

- **A command that reads a whole file shows how far it has got.** A decode of a
  feature film takes minutes and used to say nothing until it ended. The walks
  every command shares now draw a bar with the share of the input read, the
  bytes, the rate and an estimate of what is left, and a clean decode ends by
  saying `done`:

  ```text
  reading  ██████████░░░░░░░░░░  50%  1.9 GiB/3.7 GiB  40 MiB/s  eta 0:48
  ```

  Three rules decide whether it is drawn, and each is held by a test. **Only on
  a terminal**, because four tools parse oadec's stderr and most of the CLI
  tests match on it, so a piped or redirected run prints exactly what it printed
  before, byte for byte. **Only from the thread doing the work**: `decode` and
  the DAMF writer read the file a second time on another thread for the checks
  `verify` performs beside the decode, and when both walks reported, the two
  drew on one line and the percentage jumped between them -- a fast scan at 54 %
  and the slow decode at 23 %, a second apart. **One reporter at a time**, by a
  claim released on drop, so a future second walk cannot bring the defect back.
  The line is also cleared when the reporter is dropped, which covers the paths
  that leave a walk early: an error printed onto a half-drawn bar is worse than
  no bar at all.

### Changed

- **Nothing in the published tree names the machine it was written on.** Four
  files gave a usage example, a hardcoded tool path or a recorded command line
  with one user's home directory in it, which would have published a user name
  along with the code; the ADM evidence tool now asks PATH for `truehdd` rather
  than a fixed location. The audit inventory carried the same path 53 times and
  is immutable by decision, so the rule it lives under gained a stated exception
  for publication: a path that names a machine may be made repository-relative,
  because it identifies a person rather than a measurement. Nothing else moved --
  the record count, every hash, and the keys the byte-identity gate looks records
  up by were compared before and after. The ADM harness also builds beside its
  own manifest, so its target directory is ignored now.

## [0.5.0] - 2026-09-17

### Added

- **`decode --start <seconds>` begins a TrueHD decode inside the stream.** It
  swallows access units until the requested time, begins at the first one at
  or after it that carries a major sync, and says which sample that was. The
  result is not an approximation: applying a restart header re-initialises
  every substream, filter histories included, so what is written is the tail
  of a full decode, byte for byte, which a test asserts by comparing them. The
  option is refused where it cannot be honoured rather than ignored -- on an
  E-AC-3 stream, whose decoder carries enhanced coupling, a held frame and a
  pre-noise queue across frames, and on the object outputs, whose writers walk
  the whole programme for one metadata timeline. A start the stream never
  reaches is refused with the length the stream actually has, rather than with
  the complaint that belongs to a file carrying no stream at all.

## [0.4.0] - 2026-09-17

### Fixed

- **A distance- or divergence-only update is counted in the loss ledger.** The
  timeline counted `distance-dropped` and `divergence-dropped` only for an
  update that became an event. Neither value is part of the reduced object
  state, so an update changing only one of them never reached the counters,
  and the ledger stayed empty unless `--all-events`. Such an update is now
  counted when the value appears or changes, not when a later payload restates
  it; events are counted as before.
- **A trailing ADM event dropped for equalling the previous block still has its
  losses counted.** The ADM writer drops such an event, as Dolby's converters
  do, but it did so before the ledger ran. A last event that changed only an
  active object's importance, the screen reference or the trim bypass left
  `importance-omitted`, `screen-reference-dropped` or `trim-bypass-dropped` at
  zero. These are now counted for the dropped event too; the written file is
  unchanged.
- **The ADM remediation's regression stage runs on a fresh work directory and
  survives a version bump.** It decoded the audited records in sorted order, so
  the check of the one expected difference opened a DAMF that a later record
  writes and the stage died; and since 0.3.0 the version string in every
  `.atmos` header and `dbmd` chunk made 48 outputs miss their audited hashes.
  It now decodes every record before judging any and compares with exactly the
  version bytes put back: 51 records, 50 identical, the expected difference
  verified, no exit code changed.
- **`tools/regression_gates.sh` and `tools/joc_object_gate.py` say their verdict
  in the exit code.** They wrote PASS, FAIL or REGRESSED into JSON and always
  exited 0, so a chain that checked their status called a failed gate green.
  They now exit 1 when a gate failed or a title regressed and 3 when one could
  not run.
- **`tools/media_regression.sh` runs every check that needs the corpus, in one
  command with one verdict.** The media suite, the same suite without the
  corpus -- a suite that passes because it found nothing to read is the
  failure that step guards against -- the three TrueHD gates, the object gate,
  the two corruption replays and the ADM harness when its environment is
  there. Each step prints its exit code, the script fails if any step failed
  and names them. CI still cannot run any of it: the corpus is licensed
  material, tens of gigabytes of it, and no public runner may hold it.
- **A corruption campaign says what it found in its exit code.**
  `tools/replay_fuzz.py` recorded every trial and returned 0 whatever it
  found, so a runner that reads exit codes -- `tools/media_regression.sh`,
  which the same release adds -- could report that every media check passed
  over a silent accept, a fault reported at exit 0, a panic, or a timeout. A
  timeout was invisible for a second reason: it leaves a non-zero exit and
  says nothing, which is exactly what a command that caught the corruption
  looks like, so it is counted on its own now. The campaign writes `verdict`
  and `faults` beside its summary, names the command and the counter on
  stderr, and exits 1. A non-zero exit from the decoder is not a fault: that
  is the corruption being caught. The stored campaigns of the corpus are
  unaffected, 0 silent, 0 reported at exit 0 and 0 panics in all three kinds.
- **A frame with no skip field at all is a lost EMDF container where the
  substream declares one.** A substream that declares the JOC extension in its
  `addbsi` carries a container in every frame (TS 103 420 clauses 8.2 and
  8.3.1). Three places asked whether the frame carried skip bytes before they
  asked whether a container opened -- the walk `emdf` and `oamd` share, the
  statistics `verify` keeps, and the object path's payload reader -- so a
  frame with none at all was silent in all three, while the object decode held
  the matrices of the frame before it. They ask only where a container could
  be now, which leaves the exemption that matters untouched: an ordinary AC-3
  or E-AC-3 frame, in a substream that carries no EMDF, has lost nothing. No
  stream of the corpus changes: every EMDF stream measured carries skip data
  in every frame.
- **A peak data rate change is a branch point, and the previous access unit is
  measured against the rate it was carried at.** A stream declares its peak
  data rate in the major sync and may change it at a branch and nowhere else,
  so the change is the stream saying that access unit is one. This model
  counted those changes and never used them: it judged a branch only where a
  clock jumped, and title-214 splices once
  without moving either clock. Six of
  its lossless check words failed, in a stream `truehdd` calls conformant;
  four survived the fix that gave the branch to every substream of its access
  unit, and they are gone now. The signal is the stream's own and it is rare
  -- 21 of the 23 TrueHD clips measured never change the rate -- so it is not
  the latency, which breathes with the FIFO in every stream. Two conditions
  that read the rate were reading the wrong one: the branch's `data_rate` and
  the input-timing test's `over_rate` both weigh the previous access unit's
  bytes, and those bytes were carried at the rate the new major sync replaced,
  which is what this module's own documentation said. The two rates differ
  only in an access unit that changes them, so no other stream moves.
- **`emdf` walks a TrueHD stream and shows the Evolution block around the
  container.** It reported the EMDF containers of E-AC-3 skip fields and
  refused everything else, pointing at `oamd`; TrueHD carries the same
  containers in the extra data at the end of an access unit, wrapped in an
  Evolution frame with its own header, parity byte and padding. With `--dump`
  that layer is printed as well -- the header nibble and length, both
  parities, the padding, and the frame bytes in hex -- because it is what a
  decoder validates before it reads anything inside, and nothing here showed
  it. It cannot be found by scanning for the sync word: compressed audio
  carries that pattern by chance, 45 times in a title that holds 603 blocks,
  while the access unit says exactly where the block is.
- **`oadec oamd` reads E-AC-3 streams.** It walks the EMDF containers in the
  frames' skip fields as `oadec emdf` does and reports every Object Audio
  Metadata payload in the same JSON shape as TrueHD, one syncframe per unit; it
  used to refuse every AC-3-family file with exit 2.
- **`oadec emdf --dump` prints every object.** The dump showed only the first
  four objects of each payload (objects 0 to 3 of 16 on the JOC fixture).
- **`emdf` and `oamd` frame AC-3 streams with the decoder's own header.** The
  walk read every syncframe header as E-AC-3, and an AC-3 syncframe has its CRC
  where E-AC-3 has the frame size: on a 5.1 AC-3 clip it counted 902 frames and
  902 sync errors where `info` decodes 1171, and exited 7. It now frames as
  `info` and `verify` do, and an AC-3 stream reports no containers.
- **`oamd` counts what it could not read, and exits 7 for it.** It skipped a
  container that did not open, an access unit that did not parse and a failed
  extra-data check without a word, and dropped the sync errors of its walk, so
  a report missing metadata could still say clean. It now counts each of them,
  names the first, and judges the walk as `emdf` and `verify` do.
- **An EMDF container whose declared length disagrees with its syntax does not
  open, and a frame that loses its container is a fault everywhere.** The
  parser refused `emdf_container_length` only when it ran past the data, so a
  wrong length opened as if it were right, and a walk stepping over the
  container by that length could skip the next one; every stream measured
  writes the length exactly, 23 389 containers in 26 files. `verify` counted a
  frame whose skip fields held no container that opens and even named it as the
  first problem, yet called the file clean, and the object and PCM decodes held
  the previous matrices without a word, and `emdf` and `oamd` reported nothing
  for a frame whose container was erased. In a substream that carries EMDF such
  a frame now makes `verify`, `emdf` and `oamd` exit 7 and fails every E-AC-3
  delivery, whether its container is erased or broken. Skip fields may carry
  other data, so in a substream with no EMDF at all they are not a fault: two
  AC-3 clips fill them in some 1 100 frames, and a configuration 4 stream in the
  frames of its AC-3 core. No clip of the work directory changes.
- **`emdf` and `oamd` decide with the checks `verify` makes.** They judged a
  stream by what their own walk read, and missed every fault the walk does not
  read: the bytes the framing skipped or left trailing, a failed frame CRC, a
  bit changed in the audio of a TrueHD substream, a JOC payload that cannot be
  read, a reserved JOC extension, a payload configuration outside Table 56, a
  complexity index that disagrees with the objects. On each of those `verify`
  exited 7 and both commands exited 0. Both now run the checks of `verify`
  over the stream on a thread beside their walk, exit 7 when it would, report
  its verdict and first problem under `verify`, and still count what their own
  walk finds; a file with no complete frame or access unit still exits 2. Of
  the 55 clips of the work directory, the 18 cut inside a frame or an access
  unit now fail them as they fail `verify`, and the other 37 are unchanged.
  Both commands now take about as long as `verify`: on an 838 MB E-AC-3 film
  `emdf` goes from 91 s to 123 s and `oamd` from 94 s to 123 s, where `verify`
  alone takes 118 s; on a 2.6 GB TrueHD film `oamd` goes from 1.5 s to 27 s,
  where `verify` takes 28 s.
- **Every TrueHD delivery takes the verdict of `verify` as well.** A decode
  reads only what its presentation needs, so one bit changed in a substream
  the presentation leaves out, or object metadata that will not parse, left
  the PCM and WAVE decodes at exit 0 and `compare` calling the stream
  bit-exact and clean, while `verify` exited 7. The decodes, the object
  outputs and `compare` now run the checks of `verify` on a thread beside the
  decode and count its verdict with their own. Of the 24 TrueHD inputs of the
  work directory only the clip whose object metadata will not parse changes,
  its PCM decodes from 0 to 7; a PCM decode of presentation 2 from a 2.6 GB
  TrueHD film took 68 s before and 62 s after, the 28 s scan of `verify`
  running beside it on another core.
- **`verify` and `compare` refuse a file that holds no stream.** They read a
  file with no access unit and no whole syncframe as a stream with every
  counter at zero and called it non-conformant, exit 7, where `info`, `emdf`,
  `oamd` and every decode exit 2 on the same file. Both now stop with the
  message the others print and exit 2; a stream that frames a unit and then
  fails a check is still exit 7. The TrueHD decode, which had a message of its
  own, says it with the same words.
- **A substream whose EMDF containers are all broken is judged again.** A
  frame whose skip fields hold no container that opens counts only where
  containers do open, because skip fields may carry anything else: two AC-3
  clips fill them in some 1 100 frames. A copy of the JOC fixture with every
  container broken, by its declared length or by an erased sync word, was
  clean for every command. The JOC extension declared in the `addbsi` is the
  second evidence that a substream carries EMDF, since that extension rides in
  an EMDF container (TS 103 420 clause 8.3.1); `verify`, `emdf`, `oamd` and
  the deliveries count the lost containers of such a substream now. A
  substream that carries Object Audio Metadata and no JOC, with every
  container broken, still reads like one that carries none.
- **`codecdatae` is held to the clause Table 56 cites.** The table prints 1
  for the field while clause H.2.2.3.7 of TS 102 366, which the table cites,
  says it shall be 0, and every OAMD and JOC payload measured carries 0: the
  committed fixture, sixteen clips and eleven whole JOC streams, 2,1 million
  frames. The field joins the checked rows of the payload configuration,
  pinned to 0, and a payload that carries the byte is reported with the clause
  named. No stream of the corpus changes.
- **A seamless branch reaches every substream of its access unit.** The branch
  was handed to the one restart header it was judged at, and the decoder skips
  the lossless check word where the branch is, so every other substream of
  that access unit compared a check word across the splice. Which header the
  branch landed on depends on the presentation being decoded, so presentations
  disagreed about the same access unit: on a library TrueHD track spliced
  twice, presentations 0 and 2 skipped the check at access unit 54205, the
  seamless branch of that stream,
  where 1 and 3 failed it. The branch belongs to the access unit now and every
  restart header of it hears about the branch. Two of that track's six
  failures were this artefact and are gone; the four that remain are one event
  at access unit 77078, and the four presentations agree about it. No new
  branch is judged, so no stream can gain a fault from this: the 55 inputs of
  the exit-code comparison keep their codes.
- **`info`, `oamd`, `emdf` and `decode` exit 2 on a file that holds no stream.**
  An empty or random file used to produce a report of nothing, or "nothing
  decoded", with exit 0. They now stop with a message naming the file, and
  `decode` removes the empty output it had created. The same holds on the
  E-AC-3 path, which a file takes when it opens with a sync word: on one with
  no whole syncframe `info` printed "no decodable frames" and exited 0, and
  `decode --format wav` or `pcm` exited 7 and left an empty file behind.
- **Every TrueHD delivery counts the extra-data faults `verify` counts.** A
  corrupted Evolution block (its header parity, padding, parity byte, length, or
  a container that will not open) left `verify` at 7 and every TrueHD `decode`,
  WAVE, PCM, DAMF and ADM alike, at 0; the object path skipped an unopenable
  container in silence.
- **The TrueHD WAVE mask names the channels written, or is zero.** It set
  `SPEAKER_ALL` for wide left, dropped wide right, the surround-direct pair,
  LFE2 and the top side pair, wrote LFE alone for the twelve objects of
  presentation 3, and under `--order stream` called the side pair of a 7.1
  decode the back pair. A mask is now written only when every channel has a
  WAVE speaker bit and the channels come in bit order, with one warning
  otherwise, as the E-AC-3 writer already did.
- **The 24-bit writer saturates as the object writers do.** `decode` kept the
  low three bytes of a sample, so a sample of 1 << 24 was written as zero; it
  now clamps, prints how many samples it clamped and counts them in the verdict.
  No stream measured reaches the case.
- **A mid-stream configuration change ends the output in a playable file and
  exits 7.** A major sync that changed the sampling frequency, the samples per
  access unit or the substream layout made `decode` exit 2 and leave a WAVE
  header declaring no data, while `verify` exited 7 on the same file; the ADM
  and DAMF outputs kept sizes of zero. The decode now stops at that access unit,
  finishes its files, says where it stopped and how many samples it wrote, and
  exits 7. A change before any output is still exit 2.
- **A WAVE output grows into RF64 beyond 4 GiB.** The 4 GiB check ran after the
  bytes past the limit were written, so a 16-channel presentation longer than
  about 31 minutes could not be written as WAV at all. WAVE outputs now reserve
  the `JUNK` chunk the ADM writer reserves and are promoted to RF64 by the same
  function; a WAV file under 4 GiB gains those 36 bytes, and ADM bytes do not
  change.
- **A frame that ends inside its own tail no longer fails an E-AC-3 delivery.**
  `docs/exit-codes.md` counts such a frame without changing the verdict of a
  decode, and both E-AC-3 delivery paths noted it anyway, so `decode` and
  `compare` exited 7 on the frame of *title-172* the policy was written
  about. The counts are still printed, `verify` still calls the file
  non-conformant, and a tail overrun is no longer named as the first problem
  in front of a real fault further on.
- **The object path checks the declared size of every JOC payload.** `verify`
  and the PCM path counted a payload whose syntax does not fill its declared
  size as a fault; `decode --format damf` and `adm` took it straight into the
  reconstruction and exited 0. The object path now counts it in the words
  `verify` uses and exits 7, still using the matrices that parsed.
- **A reserved `joc_ext_config_idx` is named, and the object decode can start
  on one.** `verify` counted it among the JOC parse errors and the object path
  among the metadata payload errors, holding the previous matrices without
  saying why; when the first frame carried one, `decode --format damf` refused
  the stream with exit 2. Both count it apart now (`joc.reserved_ext_config`
  in `verify --json`) and name the frame and the value, and the object decode
  starts from the zero history of clause 6.6.5 and exits 7.
- **The JOC object decode no longer reads the environment.** `OADEC_JOC_LAG`,
  `OADEC_JOC_LOW` and `OADEC_JOC_PHASE` changed the reconstruction and
  appeared in no output, so a decode repeated from its command line could come
  out different; `OADEC_DETAIL` did the same for `eac3-blocks`. They are hidden
  flags now: `--joc-lag`, `--joc-low-band`, `--joc-phase`, and `--detail` on
  `eac3-blocks`. A run that uses one says so on stderr and in the `overrides`
  list of the loss report, and a decode with no JOC reconstruction to apply it
  to refuses it with exit 2.
- **A substream frame repeated inside one frame group no longer stalls an
  E-AC-3 decode.** The programme decoder fed the repeat to the decoder of that
  substream and queued it a second time, so every later group waited for a
  frame that never matched and its audio piled up in memory: a DD+ 7.1 stream
  with every dependent frame repeated decoded to one group of 375 and exited
  0. The repeat is refused before the decoder sees it and counted, the stream
  exits 7, and the rest of the programme is bit-identical to the well-formed
  stream.
- **A dependent substream that disappears holds back only a few groups.** Its
  last frame never came out of its decoder, so every later group queued behind
  it until the end of the stream. When `MAX_PENDING_GROUPS` groups are waiting
  the substreams holding back the oldest one are flushed, and a member whose
  frame still does not come is left out of that group. Both are counted
  (`stalled_substreams`, `missing_substream_frames`), `verify --json` records
  the widest the window got, and such a stream exits 7.

### Added

- **`verify --decode` evaluates the lossless check words.** The integrity pass
  makes no samples, so the check word a restart header carries was only ever
  evaluated by a decode, for one presentation. With the flag, `verify` decodes
  every presentation the stream carries and reports the words evaluated, failed
  and skipped, and a failed word or a decode that stops early makes the stream
  non-conformant. Without the flag the statistic is null rather than zero.

- **`verify` holds E-AC-3 object streams to Table 56 and clause 8.3.** The EMDF
  payload configuration of every OAMD and JOC payload is checked against
  TS 103 420 Table 56, and `complexity_index_type_a` against the object total
  of the Object Audio Metadata, as `payload_config_violations` and
  `complexity_mismatches`. Both make `verify` exit 7 and neither changes the
  verdict of a decode, since neither touches the audio or the metadata.
  `codecdatae` is not pinned: the table prints 1 where the clause it cites
  requires 0, and every payload measured, over 2.1 million frames, carries 0.

- **A verification round on material nothing was fitted on.**
  `docs/audit/2026-09-14-verification-report.md` and
  `docs/audit/evidence/verification-2026-09-14/`: every gate re-run with the
  media; sixteen TrueHD Atmos titles against Dolby, `truehdd` and FFmpeg; six
  E-AC-3 JOC titles against Dolby's object decoder, with the residual split by
  dither and by subband and a reordering of the subband 0 correction measured and
  ruled out; a 212-case command matrix, run again at the head of the branch; an
  adversarial review of the post-audit code by a second model, and a review loop
  over the finished branch; and the long-form FourCC of an ADM file beyond 4 GiB
  put to every reader.

### Changed

- **The README, the conformance matrix, `docs/joc.md` and `docs/dolby-tools.md`
  say what was measured.** Presentation 3 is bit-exact with Dolby's object
  output at a dialogue norm of −31 dB; at any other, Dolby applies the dialnorm
  gain and ±1 LSB triangular dither and nothing else differs. JOC objects are at
  29.6 to 50.5 dB (worst object of a title) and 39.6 to 65.4 dB (median) over
  twelve titles, where the README said 40 to 56 dB per object. Five matrix rows
  the ADM remediation closed no longer read FAIL. Three evidence notes carry a
  superseded or withdrawn banner, and `tools/three_way.py` says to decode the
  FFmpeg reference with `-drc_scale 0`.
- **ADM files beyond 4 GiB stay `RF64`.** ITU-R BS.2088-2 names the long form
  `BW64`, but with only those four bytes changed `bwf_info` hangs and
  `atmos_info` 1.1 and 5.7.2 and the Dolby Atmos Conversion Tool refuse the
  file, while all of them read the `RF64` form. The ADM audit's D14 closes as a
  measured deviation from BS.2088.

## [0.3.0] - 2026-09-14

### Fixed

- **The ADM writer writes the gain of an active object.** It never had: a
  muted or attenuated object came out at full level in any ADM consumer, and
  the 2026-09-11 audit rated it P1 because Dolby's own converters keep the
  gain. It is written as they write it: linear, ten decimals from float32
  arithmetic (`0.5011872053` for -6 dB, `1.4125375748` for +3 dB),
  `0.0000000000` for minus infinity, nothing at 0 dB; a gain-only change gets its own block;
  the inactive marker (gain `0.0` with importance 0) is unchanged. The Dolby
  Conversion Tool reads -6, +3, -inf and -12 dB back from the file, and its own
  ADM of the same scene carries the same four strings. No stream in the corpus
  has a gain other than 0 dB, so no audited output changed.
- **Intermediate-spatial-format elements are no longer dropped in silence.**
  A programme with ISF objects lost their audio and metadata in both object
  formats without a word, and the TrueHD driver hard-coded the count to zero.
  The count now comes from the major sync; `decode --format damf|adm` refuses
  such a programme with exit 2 and names the ISF type and count, and `--isf
  drop` writes the rest and exits 4. A positioned mapping stays open: ETSI TS
  103 420 gives ring counts, not positions, and there is no Dolby reference.
- **Every lossy mapping of the object outputs is declared.** The writers had no
  diagnostic path at all: a replaced ramp, an omitted importance, a dropped bed
  event, a collapsed size, a dropped ISF element and a non-48 kHz programme all
  left with exit 0. A loss ledger now counts each of seventeen kinds where it
  happens and the run prints one line per class: profile reductions (the
  profile has no field; Dolby drops them the same way), semantics neither DAMF
  nor the profile can represent, oadec's own approximations, and losses the
  user asked for or the input forced, which exit 4. `--loss-report FILE` writes
  the ledger as JSON. An integrity fault still wins (exit 7). Policy in
  `docs/exit-codes.md`.
- **Object size keeps its three axes to the programme model.** The width,
  depth and height an object was authored with were collapsed to the first
  axis before either writer saw them. The model carries all three; the writers
  write the width, which both formats require to be one value, and count every
  event whose axes differ.
- **An ADM at a rate other than 48 kHz is refused.** The profile allows 48 000
  only (table 23); a 44.1 or 96 kHz programme used to be written against it
  without a word, with the 250-sample constant scaled by the rate. Exit 2 by
  default; `--adm-allow-non-profile-rate` writes it and exits 4.
- **Objects are numbered from `AO_100b` whatever the bed.** With
  `--no-bed-conform` and fewer than ten bed channels the IDs started below the
  range table 17 reserves for objects; Dolby's converter numbers from `AO_100b`
  regardless. More than 118 objects is refused instead of overflowing the
  range. The `--no-bed-conform` ADM of the audited clip is the one audited
  output whose bytes changed: same audio, same blocks, Dolby's IDs.
- **Block tiling on unusual event streams.** The ADM writer sorts events, ends
  the last block at the programme end, drops and counts events at or beyond
  it, gives a late first event its own block instead of losing its arrival
  time, and keeps the last of two events at one sample and counts the other.
  Its block lists on the audit's out-of-order and beyond-the-end cases now
  equal the Dolby Conversion Tool's. The DAMF writer writes out-of-order events
  as delivered and declares them (exit 4) rather than buffering a whole film.
- **`--presentation` is refused with the object formats unless it is 3.** It
  was accepted and ignored. It is optional now (WAV and PCM keep 2 as their
  default), and `--fps` sets the DAMF header's frame rate (23.976, 24, 25,
  29.97 or 30; 24 as before).

- **E-AC-3 dependent substreams are decoded.** A Dolby Digital Plus 7.1
  programme used to come out as its 5.1 core with `verify` calling the file
  clean; it now decodes to all eight channels, and each one pairs with FFmpeg's
  by at least 53 dB. Across the 40 eight-channel tracks in one library, 40 give
  eight channels and 320 channel comparisons give no mismatch. Two custom
  channel maps occur in the wild and the file name does not say which: 0x1a00
  is 7.1 and 0xa010 is 5.1.2.
- **Corruption reaches the exit code.** `verify` caught every one of 220
  injected bit errors and exited 7; `decode --format damf` produced Atmos
  objects and metadata with exit 0 and no diagnostic on 99 of them. Every
  delivery path now decides with the list `verify` uses and exits 7, and
  `docs/exit-codes.md` writes the policy down. Replaying both campaigns: 0
  silent, 0 panics.
- **Sparse JOC matrices.** Clause 6.6.2's pseudo-code is wrong in three places,
  and Dolby's decoder disagrees with all three: an unselected channel takes the
  code that dequantises to zero gain, not the printed 50 or 100; the channel
  index accumulates from the resolved previous index; and the coefficient chain
  runs unbroken across the bands whatever channel each one selects, instead of
  restarting at the offset every time the channel changes. Measured on every
  sparse frame there was, and then on fifty-five times as much: one clip of
  title-069 holds 825 sparse objects and no steep object at all, and with all
  three corrections its sparse frames sit at 46,78 dB against Dolby where the
  rest of the clip is 46,69. The printed reading puts them at -3,92. The seed of the chain is the printed 50/100 and
  stays there; reading it as 48/96 costs 50 dB. `--sparse-as-printed` restores
  the printed reading. The first parameter band's channel index is no longer
  taken modulo the channel count, which clause 6.6.2 does not ask for: a band
  whose index names no channel now selects none of them instead of wrapping
  onto a real one. No conforming stream can tell the difference.
- **The steep interpolation switched one time slot too late.** `joc_offset_ts`
  is one-based (clause 6.3.4.4 defines it as the transmitted bits plus one) and
  the `ts` of clause 6.6.5 counts from zero, but the printed pseudo-code
  compares them directly. Dolby's decoder switches at the slot the offset
  names. Steep is 737 503 of 32 493 245 object updates, so this reaches most
  streams: title-080's worst object goes from 25,24 dB against Dolby's
  objects to 49,93 and its median from 47,76 to 65,44; title-157's
  frame 581 from 23,51 dB to 58,90. Titles with no steep object are
  bit-identical either way. `--steep-as-printed` restores the printed
  reading.
- **The JOC downmix input mapping was written for configuration 1 alone.**
  Table 47 of TS 103 420 ends configuration 1 in the rear surround pair and
  configurations 2 and 4 in the top front pair; reading all three the same way
  leaves a configuration 4 stream's height channels unmapped. It refused the
  decode rather than producing wrong output, and it had never fired because
  configuration 4 needs a seven-channel downmix, which needs a dependent
  substream, which this release is the first to decode. Three library titles
  carry configuration 4 and their objects now come out at 50,13 dB worst
  against Dolby's. Reading every Dolby track of every file rather than the first
  finds five such tracks in the library and none at all at configurations 1
  and 2: `tools/joc_config_sweep.py`. Swapping the top front pair costs 29 dB, so the order is
  measured.
- **Dolby's object path reads the TrueHD major sync far more strictly than
  ordinary decoding does.** Of nine bits edited with the defined CRC-16
  repaired, eight are refused -- reserved bits, an undefined flag, a lower peak
  data rate, a cleared variable-rate flag, a DRC start-up gain, a mix level --
  while a legal change to `extended_substream_info` is accepted, and every one
  of the edited streams still decodes at presentation 2 and at presentation 16
  with the default channel configuration. That weakens the reading that
  `2ch_control_enabled` is necessary for the object presentation: clearing it
  refuses, but so does changing a dynamic-range gain, which cannot be causal.
  The correlation across six unmodified titles is untouched.
- **`--no-dither`, `--no-tpnp` and `--ecpl-spec` reach the object path.**
  `decode --format damf` on an E-AC-3 stream built the core decoder with its
  defaults and ignored all three, so three measurement flags read as applied and
  were not. `--core-only` is now refused with an object output rather than
  quietly ignored: the object programme is the whole programme. Two media tests
  hold both.
- The EMDF container is looked for where TS 103 420 clause 8.2 puts it, the
  last dependent substream, and `auxdata` is read where clause 4.4.4 puts it.
  `eac3-joc-config` no longer skips dependent substreams, which would have made
  it a silent no-op on exactly the streams it exists to interrogate.
- The media suite fails when it cannot reach the media. It used to report
  "10 passed" in 0.00 s with `OADEC_MEDIA` unset, and CI now has a job that
  fails if that comes back.
- **`verify` reads the object metadata it was counting.** On TrueHD it walked
  the Evolution payloads, tallied their ids and bytes, and never parsed one, so
  a malformed Object Audio Metadata payload was invisible to it. Thirteen
  library titles of 198 carry a truncated element in their first access unit --
  `truehdd` warns about the same one -- and on every one of them
  `decode --format damf` exited 7 naming the fault while `verify` said CLEAN at
  exit 0, after printing that `verify` reports the same faults. It does now: the
  payloads are parsed, their errors count towards the verdict, and the tally is
  printed beside the other integrity lines.
- **A TrueHD sampling-rate change is refused instead of ignored.** The guard on
  a mid-stream configuration change compared the samples per access unit, which
  is `40 * (fs / 44100)` truncated and therefore cannot tell 48 kHz from
  44,1 kHz, 96 from 88,2, or 192 from 176,4. A spliced stream that changed
  family decoded with exit 0 and a WAVE header carrying the rate of the first
  major sync. The rate is now compared in its own right, by a named list of the
  fields that make a configuration unusable, and the diagnostic says which field
  changed and at which byte.

### Added

- **`--adm-interpolation real`.** An opt-in mode that writes each block's
  `interpolationLength` as the stream's own ramp instead of the profile's
  fixed 250 samples, so a consumer that honours BS.2076 interpolation follows
  the OAMD trajectory exactly (the audit measured the profile's approximation
  at 36.5-63 dB below signal on film, 6.9-17.4 dB on a fast scene). The file
  is outside the Dolby Atmos master ADM profile and says so: the `dbmd` tool
  string carries the mark, stderr says it, and the mode refuses
  `--dolby-origin-tag`. The default is unchanged and stays byte-identical to
  the audited output.
- **End-to-end tests of the object outputs.** A writer-level round trip in
  `oadec-spatial` read back by an independent RIFF/chna/axml walker; a CLI
  test on two committed Dolby Encoding Engine encodes of one synthetic scene
  (E-AC-3 JOC, 113 KB; TrueHD Atmos, 546 KB; provenance in
  `crates/oadec-cli/tests/fixtures/README.md`), TrueHD and JOC separately; a
  media-gated gate that the default ADM of title-137-head50m stays byte-identical to
  the audited file (the crate version in the `dbmd` tool string aside); and a CI job that runs the audit toolkit's 136 self-tests
  and its 27 writer-level cases, each with an expectation.
- **The ADM remediation report** (`docs/audit/adm-remediation-report.md`) with
  its evidence under `docs/audit/evidence/adm-remediation/`: every audited
  decode replayed against its recorded hash, the Conversion Tool's read-back
  of the new gains, Dolby's validators on the tagged file, and the EBU ADM
  Renderer on the gain file and the real-ramp mode.

- **Object gain and object size are counted rather than assumed absent.** Both
  fields are parsed and neither had ever been seen in a real stream, which was
  an impression rather than a measurement. One function counts them for both
  codecs -- gains other than 0 dB by decibel value, mutes apart, non-zero sizes
  -- and `verify`, `info` and `oamd` all report it.
- **A second, independent guard on the JOC matrix alignment.** `MATRIX_ALIGN`
  is fitted rather than specified, so no unit test can judge it and the mutation
  pass reports it undetectable by design. It had one guard, an indirect margin
  in a single media test with a single stored reference. It now has a direct one
  on a real stream that played no part in fitting it: the alignment in use must
  beat the slot either side of it against Dolby's object decoder, with the
  neighbours derived from the constant and no threshold anywhere. On that clip
  the fitted value wins by 2,66 and 2,83 dB.
- **96 kHz TrueHD, decoded and checked.** Every stream this project had measured
  was 48 kHz, so the doubled-rate branch had never run on real material. One
  track in 221 across 525 library files is 96 kHz; all three of its presentations
  come out byte-identical to `truehdd` and presentation 2 is bit-exact against
  FFmpeg over 2 880 000 samples on eight channels. 192, 176,4, 88,2 and 44,1 kHz
  have no material anywhere and stay untested.
- Authored ground truth for the dependent-substream merge. A Dolby Digital Plus
  7.1 stream made by Dolby's own encoder from eight tones, one per channel,
  decodes so that every channel carries its own tone at -20,0 dBFS with the
  loudest tone belonging to another channel 108 to 191 dB below, and FFmpeg
  gives the identical assignment. `--core-only` on the same clip shows what the
  defect delivered: a left surround holding the back-left tone at -20,0, the
  side-left at -21,2 and the side-right at -26,2. Clause E.2.8.2's
  replace-and-add, measured. Kept as a media test that fails by 197 dB if the
  side and back pairs are swapped.
- The clean experiment the presentation-16 question needed, by authoring the
  stimulus instead of editing a finished stream. DEE writes
  `2ch_control_enabled` clear when `presentation_2ch/drc_default_on` is false,
  and Dolby's object path opens the result -- in the same session where it
  refuses all three library titles that carry the flag clear. Both encodes of
  the controlled scene are the same size, `oadec info` differs in that one line,
  and the object audio is byte-identical. So the field that correlates perfectly
  across six titles is **not sufficient**, and the earlier bit patch that seemed
  to show necessity was measuring the edit rather than the field. Nor is the
  content: each refused title's own objects, decoded here and re-encoded by DEE,
  are opened by the same object path that refuses the originals. The same holds
  for the other refusal, the configuration 0 stream Dolby gives six channels:
  its own objects come back as sixteen that Dolby opens, on the head clip and on
  a mid-file cut, with the accepted title at sixteen either way.
- A measurement of the test suite, by writing bugs into the decoder. Twenty-four
  load-bearing constants and expressions changed one at a time, and four real
  holes found and fixed: the object-metadata sample-offset and ramp-duration
  tables had no test at all, the TrueHD major-sync polynomial could be changed
  untouched because everything that used it both wrote and checked with it, and
  the clean-or-not verdict could be short-circuited to true in both the library
  and the command line. One survivor should survive, because the matrix
  alignment has no specification behind it and only the media suite can judge
  it. `tools/mutants.py` refuses to start on a dirty tree and undoes every
  mutation through git.
- A corruption campaign for the dependent-substream path, which the two existing
  ones cannot reach because neither of their streams has a dependent substream.
  150 single-bit sites: no panic, no silent success, exit 7 everywhere -- and no
  exercise of the parser at all, because every one lands under the frame CRC. So
  a second campaign repairs the CRC after the flip and stays inside `bsi`, where
  the parse is the only thing that can notice: 200 sites, 0 panics, 159 reported
  and 41 silent with the audio byte-identical to the clean decode, which is what
  a well-formed stream saying something different should produce. Silently
  corrupted output: 0 of 350 across both.
- Defect 4's premise, read off the streams instead of a decoder. A frame is 24
  time slots, so a zero-based index into it takes 0 to 23 and a one-based one
  takes 1 to 24. Over 515 205 steep objects in three whole streams the offset
  takes every value from 1 to 24, never 0 and never more than 24. And the printed
  reading does not merely mistime the 19 950 that carry 24: it never applies
  their data point at all, because a switch at slot 24 of a frame whose slots are
  0 to 23 never happens. That is one steep object in twenty-five whose
  transmitted matrix the printed reading discards.
- The last open question about the decoder itself, closed by asking one more
  question of it. A frame that had been reported as an unexplained outlier --
  34,6 dB where its clip sat at 44,4 -- turns out to be the tenth worst of the 99
  frames in its window and the 48th of 299 in a wider one, in a passage where
  this decoder and Dolby's agree at 40 dB throughout. Nine frames of that window
  are worse and none is sparse. The mistake was comparing one frame with a
  median and never asking where it ranked among its neighbours.
- Confirmation for the titles Dolby will not open. The object output for those
  streams used to have nothing to check it against, which is why the refusal
  mattered here at all. All 89 of them decode to object audio byte-identical to
  `truehdd`'s, with 14 that Dolby opens as a control: 103 of 103, over 3,9 GB.
  The refused set is not an unconfirmed set.
- The same question put to the TrueHD side of the library, and the answer it
  gives about a standing claim. Dolby's object path opens 105 of 194 object
  presentations across 186 files and refuses 89, so the `presentation=16`
  refusal is 46 per cent of a catalogue rather than three odd titles -- stable
  across runs and cut lengths, specific to the object mode, and opened by two
  other decoders. **`2ch_control_enabled` is retired**: perfect across six
  titles, it is clear in 76 that Dolby opens and 83 it refuses. The best
  predictor left is `twoch_dialogue_norm`, 32 to 37 with opening and 63 or 31
  with refusal, agreeing on 187 of 194 -- the same family of field, and still a
  correlation no instrument here can test.
- Material where the steep branch of clause 6.6.5 is the rule instead of the
  exception, and a gate on it. Three authored scenes say what provokes it: a
  sweep every half frame gives 15 steep objects of 4 695, teleporting between
  opposite corners gives 45 and all of them in the first three frames, and
  objects arriving out of silence mid-file give **1 410**, from frame 63 to the
  end. This encoder answers movement with smooth interpolation and the arrival
  of level with the steep branch, which is why film soundtracks carry steep
  objects at all. On the third scene, against Dolby's decode of the stream its
  own encoder wrote, the reading in use is 51,39 dB median where the printed one
  is 45,93, better on five elements of five -- kept as a media test that fails
  when the two readings are swapped. Neither sparse matrices nor two data points
  could be authored at any data rate or from any scene tried.
- A library-wide answer to what Dolby's own object decoder opens: 226 Dolby
  Digital Plus tracks across 210 files, 223 opened as sixteen objects and **two**
  refused. The one stream known to be refused is not a singleton -- title-186,
  a streaming release, gets the same six channels. With nine configuration-0
  streams instead of two, exactly one field splits the refused from the
  opened: `dialnorm`, 31 in both refused and 23 to 27 in every accepted one.
  Neither half is the answer alone, since Dolby opens seven configuration-0
  streams and 90 streams carrying `dialnorm` 31. That conjunction is a
  candidate and not a finding: with two refused streams among 225 there are 25
  200 ways to choose two rows, and a search over 13 530 field pairs is of the
  same order, so a pair that isolates exactly those two is what chance
  produces. `tools/ec3_patch_dialnorm.py` can move the field and repair the
  frame CRC exactly -- it round-trips byte for byte -- and the answer is still
  no: Dolby refuses a patched stream for a legal value that is not 31, so it
  is reacting to the edit. A fourth instrument with a limit on it, and a false
  positive caught by its control.
- A third decoder's opinion, which is neither ours nor Dolby's. `truehdd` 0.6.1
  opens the object presentation on all six TrueHD Atmos titles, including the
  three Dolby's object path refuses, with the element counts oadec reports and
  `.atmos.audio` files that carry the same MD5 -- 212 527 200 element-samples,
  zero differing. That does not say why Dolby refuses, but it separates *Dolby
  refuses these three* from *these three are not object programmes*. The
  presentation-3 baseline now covers six titles rather than three.
- A unit test for the OAMD event-timing equation of TS 103 420 clause 5.3.2,
  `start_sample = sample_offset + 32 x block_offset_factor`, over seven
  combinations. It is the one field whose value the two decoders disagree
  about: `truehdd` drops the second term, which puts one event in five 32
  samples early. Modulo the 1 536-sample codec frame the clause names, oadec's
  event positions take four distinct residues over seven streams and
  `truehdd`'s take seven, so the streams say the same thing the clause does.
- `oadec atmos-author`, which writes a Dolby Atmos master from a scene
  description so that a decode can be checked against authored metadata rather
  than against another decoder. A second scene settles object gain and object
  size: Dolby's encoders carry neither. An object authored at -24 dB comes back
  at the same level as one authored at 0 dB with gain 0 in its metadata, and a
  sized object is spread over seven to eleven encoded objects with size 0 and
  its energy within a decibel of what went in. `tools/ground_truth.py` reads
  both fields back and measures the essence level. Dolby's `atmos_info` accepts the master; DEE
  encodes it both ways; seven static object positions come back exactly, at
  sample offset zero, through both TrueHD Atmos and E-AC-3 JOC.
- `--core-only` on `decode` and `compare`, which writes the independent
  substream's channels alone -- the 5.1-compatible decode clause E.2.8.2
  allows, and what a reference decoder limited to 5.1 produces.
- `verify --json` reports the programme's substreams, the JOC syntax each
  stream uses branch by branch, and the frames where the rare branches occur,
  so a clip that exercises one can be cut.

- `oadec eac3-joc-offset`, which rewrites `joc_offset_ts_bits` (clause 6.3.4.4)
  in every JOC payload and changes nothing else, beside the existing
  `eac3-joc-config`. Both are instruments against oadec itself and **neither
  works against the Dolby decoder**: it discards a payload that has been
  rewritten and holds the previous matrix, whatever the new value says. That
  withdraws the support for one earlier conclusion -- relabelling a working
  stream from configuration 3 to 0 makes Dolby drop to six channels, but so
  does discarding the payload, and the experiment cannot tell them apart. The
  claim does not survive either: a second stream carrying configuration 0
  unmodified, title-061, is decoded to sixteen objects by Dolby and agrees with ours
  to 52,44 dB at worst. Whatever makes it refuse the other one belongs to that
  stream.
- The parsers now report where they found things: `Frame::skip_bits` gives the
  bit offset of each skip field, and `container::Payload::data_bit` the bit
  offset of a payload's first byte. Between them a tool can reach a field
  inside an EMDF container and rewrite it in place.
- `docs/evidence/2026-09-10.md`, which records that the TrueHD object
  presentation is bit-exact against the Dolby decoder's own object output.
  That decoder refuses a raw elementary stream but takes the same audio in an
  MP4; with that, title-137's twelve objects and title-171's sixteen come out
  identical, all 60 909 600 and 30 720 000 samples, worst difference zero.

## [0.2.0] - 2026-09-10

### Fixed

- **The JOC mixing matrix was ten time slots out of step with the subband
  samples.** Clause 6.6.6 pairs slot `ts` of the samples with slot `ts` of
  the matrix and says nothing about the analysis bank in between. Measured
  against the object output of the Dolby decoder on three titles from three
  encoders, the matrix belongs with the samples the bank produces ten slots
  earlier, sharply: a slot either way costs more than 20 dB. Correcting it
  takes the residual against Dolby from about -15 dB to below -70 dB in the
  bands where the core decode is itself exact.
- **The 90-degree phase shift of downmix configurations 3 and 4 is not a
  rotation at the bottom of the band.** Rotating every subband by -j is right
  above 141 Hz and wrong below it, because subband 0 straddles direct current
  and the image of a real signal's negative frequencies falls inside its
  passband; the objects lost up to 14 dB under 50 Hz. The operator Dolby uses
  was measured (the identity at direct current, -j by 141 Hz, the same on
  every title) and is applied as a 37-tap filter across time slots.
  `--flat-quadrature` restores the plain reading for measurement.
- **The dither was 3 dB louder than Dolby's.** ATSC A/52 clause 7.3.4 offers
  0,707, 0,75 and 0,5 as scalings and leaves the sequence to the
  implementation. Which one Dolby uses is measurable without their sequence:
  the power ratio between their dither and ours is 2,00 on fifteen channels
  of three streams, so theirs is 0,5. Matching it is worth 1,76 dB on every
  channel of every stream.
- Together the three above take the per-object distance to the Dolby
  decoder from 11-15 dB to 40-56 dB, which is the floor the unshared
  dither sets. `docs/evidence/2026-09-09-c.md` has the measurements.
- **The two metadata commands reported nothing instead of refusing.** `oadec
  oamd` walks TrueHD access units and an E-AC-3 file has none, so it printed
  nought payloads and called the result clean; `oadec emdf` walks E-AC-3
  frames and answered a TrueHD file with nothing but sync errors. Each now
  says what the file is and points at the other. `emdf` also counts the frames
  it could not parse rather than passing over them.
- **`oadec emdf` missed half the EMDF containers and invented errors.** It
  hunted the sync word in the raw frame bytes, so it found only the containers
  that happened to land on a byte boundary: 480 of 976 on one stream, 208 of
  1250 on another, with twenty-odd "malformed container" reports that were
  false syncs in audio data. It now parses the frame and reads the skip
  fields, where the containers are, and agrees with `verify` to the container.
  A new opt-in test holds the two to the same count.
### Added

- **Enhanced coupling** (ATSC A/52:2018 clause E.3.5.5) decodes end to end.
  ETSI TS 102 366 V1.4.1 reduces the tool to a real-valued gain and marks the
  angle and chaos fields reserved; V1.2.1 of the same document and both ATSC
  editions carry the full complex process and count the coordinate field nine
  bits longer. Both Dolby decoders on hand return bit-identical audio whether
  the angle and chaos carry zeros or a full spread, so the amplitude-only
  reading is the default and `--ecpl-spec` selects the ATSC one.
- **Transient pre-noise processing** (clause E.3.7) is applied. The correction
  reads across the previous frame and can be aimed at a transient in a later
  one, so decoded samples are released only once no future frame can rewrite
  them; frames still come out whole, in order and the same length.
  `--no-tpnp` keeps the old behaviour.
- **JOC clip gain** (ETSI TS 103 420 clause 6.3.3.2) is applied to the object
  program. Encoding one Atmos master at two levels shows the encoder divides
  the whole downmix, LFE included, by it. `--no-clip-gain` keeps the old
  behaviour.
- `tools/gen_joc_quadrature.py`, which measures the low-band quadrature
  operator against the Dolby object decoder and prints the table.
- `tools/sweep.py` records each JOC track's downmix configuration, object
  count and clip gains, which is how the one configuration 0 stream in the
  library was found.
- `oadec eac3-ecpl-inject`, which rewrites a stream's standard coupling as
  enhanced coupling so a tool nothing emits can be tested, and `oadec-bits`
  gained the `BitWriter` it needs.
- `verify --json` reports `ecpl_frames`, `tpnp_frames`, the transient
  parameters and the frames that carry a clip gain.
- `tools/two_way.py` compares a decode with the Dolby one where FFmpeg cannot
  follow, and `tools/tpnp_window.py` measures what the transient correction
  changes.
- `oadec thd-demux` splits a Blu-ray audio dump that interleaves TrueHD access
  units with the AC-3 core frames of the same track. Such a file is refused
  outright by FFmpeg and MediaInfo; the split is exact because both streams
  carry their own length.
- The stream sniffer looks for a TrueHD major sync with an access-unit chain
  behind it, so a dump that opens with an AC-3 core frame is no longer routed
  to the E-AC-3 decoder.


- `oadec-bits`: MSB-first bit reader with windowed peeking, the TrueHD
  CRC-8/CRC-16 polynomials and the parity helpers.
- `oadec-truehd`: access-unit framing and resynchronisation, major sync with
  the extra channel meaning, substream directory, extra data with Evolution
  containers, the complete substream syntax (restart header, block header,
  `0x31EA`/`0x31EB`/`0x31EC` matrices, FIR/IIR filters, Huffman and plain
  block data, segment terminator, parity and CRC), the sample decoder for
  presentations 0–3 with lossless checks, and the timing model with
  seamless-branch judgement and duplicate detection.
- `oadec-emdf`: EMDF/Evolution container parser and the Object Audio
  Metadata payload of ETSI TS 103 420 §5.5 (program assignment, object,
  trim and extended object elements; unknown elements skipped by size).
- `oadec-spatial`: program model and event timeline, DAMF writer
  (`.atmos`, `.atmos.metadata`, `.atmos.audio` as 24-bit CAF), ADM BWF
  writer (RIFF or RF64 with `axml`, `chna` and `dbmd` chunks).
- `oadec-eac3`: AC-3 and Enhanced AC-3 core decoder from ETSI TS 102 366
  (both syntaxes, coupling, rematrixing, spectral extension, the adaptive
  hybrid transform with vector and gain-adaptive quantization, delta bit
  allocation, block switching, dither), with the skip fields captured for
  EMDF. Enhanced coupling is parsed but not decoded; transient pre-noise
  processing is parsed but not applied.
- `oadec-joc`: the JOC side information (ETSI TS 103 420 clause 6), the
  64-band complex QMF bank (clause 7) and the object reconstruction, with
  the -j rotation of the surround pair for the phase-shifted downmix
  configurations.
- `oadec` command line: `info`, `verify [--json]`, `decode` to `pcm`,
  `wav`, `damf` or `adm` (TrueHD presentations and E-AC-3 JOC objects),
  `compare` against a raw PCM reference (24-bit integer for TrueHD, 32-bit
  float for E-AC-3), `oamd` and `emdf` payload dumps.
- `tools/three_way.py`: oadec against FFmpeg and a Dolby decode of the same
  stream; `tools/gen_joc_tables.py`, `tools/gen_vq_tables.py`: format
  tables from the specification files.
- `tools/adm_diff.py`: structural comparison of two ADM BWF files.
- Documentation: format notes (`docs/truehd.md`, `docs/oamd.md`,
  `docs/eac3.md`, `docs/joc.md`), the behaviour of the Dolby command-line
  tools (`docs/dolby-tools.md`) and the evidence reports under
  `docs/evidence/`.

### Changed

- `Decoder::decode` returns `Option<Decoded>` and `Decoder::flush` drains what
  the two lookaheads hold, so no frame is lost at the end of a stream or after
  an error. Streams that use neither tool are never held and decode
  byte-identically to before.

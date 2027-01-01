# Object Audio Metadata as `oadec` reads it

The OAMD payload (ETSI TS 103 420 V1.2.1, clause 5.5 syntax, clause 5.6
semantics) travels as payload id 11 inside Evolution frames (TrueHD extra data)
and EMDF containers (E-AC-3 skip fields). `crates/oadec-emdf/src/oamd.rs`
implements the whole syntax; `oadec oamd` walks a TrueHD or E-AC-3 stream and
reports.

## Conventions pinned on real streams

* **Six other flag arrays are transmitted from element 0.** `content_description[]`,
  `obj_basic_info[]`, `trim_balance_presence[]`,
  `ext_prec_pos_presence[]`, `bed_channel_assignment[]` and
  `nonstd_bed_channel_assignment[]` are read as unsigned integers; element `k`
  of an `n`-bit array is bit `n − 1 − k`. TS 103 420 does not print the order
  of the bits of an array. The extended-precision measurement below tells x
  from z in `ext_prec_pos_presence[]`. Reversing three bits leaves y in the
  middle. The repository infers the other five orders using the same rule.
  The 64 OAMD streams measured in round 6 carried only dynamic objects and an
  LFE, with neither mixed status nor an extended object element. Round 14 found
  real E-AC-3 streams carrying mixed render updates.
* **`obj_basic_info[]` is pinned by table 30 and the rule, without a Dolby
  anchor.** Table 30 and the syntax of clause 5.5.10 agree: element 1 is
  `object_gain_idx`, element 0 `b_default_object_priority`, so the gain is bit 0
  and the priority bit 1 of the two-bit field. The parser had them the other
  way round until round 6, and its own test had been written to the parser
  (`reuse_mixed_and_differential_updates_follow_the_previous_block` sent `0b10`
  for "gain only"). An independent writer that read the standard from its text
  alone chose the reverse order too. H1 in
  `crates/oadec-emdf/tests/oamd_r6_standard.rs` builds a mixed basic update by
  hand from the standard.
* **Table 31 disagrees with its own syntax.** Clause 5.5.11 asks
  `obj_render_info[0]` for the position, `[1]` for the zones, `[2]` for the size
  and `[3]` for the screen reference; table 31 lists the position at index 3,
  the zones at 2, the size at 1 and the screen reference at 0 (PDF page 49).
  Input/output measurements on Dolby's consumer renderer matched mixed and
  equivalent full updates for all 15 nonempty masks with both snap values in
  three scenes (90 of 90). Reading the syntax indices as bit numbers puts
  position and distance at bit 0, zones and elevation at bit 1, size at bit 2
  and screen reference at bit 3, as measured. Table 31 gives the reverse
  mapping when read as bit numbers. Groups are read in syntax order, followed
  by `b_object_snap`.
* **Two presence arrays name their elements from the top.** The syntax asks
  `ext_prec_pos_presence[2]` for x and `[0]` for z, and `trim_balance_presence[4]`
  for the centre trim and `[0]` for the surround balance (table 34). By the rule
  above element 2 of three is bit 0, so x is bit 0 and z bit 2. These fields do not
  change how many bits are read, so no size check can tell, and neither can a
  pattern like `0b101`. The code had x at the top bit until the one stream in 144
  titles with extended precision showed otherwise: read that way 1 762 of its 4 052
  positions land outside the room, against none, and z moves with eight times the
  jitter. `truehdd` reads it the same way and agrees to the sample.
* **Element sizes are byte-tight.** `oa_element_size` covers the alternate id,
  the discard flag, the element and its padding; on 1,344,146 payloads of the
  six-film corpus every element ends within 7 zero bits of its declared size,
  which is the strongest available check that every field was read at the
  right width. The exception is the first payload of a segment, at the start of a
  stream or at a seamless branch, whose size belongs to some other payload: title-157 declares 34 bytes for an object element that needs 47, and seven of 144
  TrueHD Atmos titles declare 9, 34 or 51 for one that fits in fewer, 4 to 28 bits past
  the end of the payload. This was once held to be a payload cut short, because `truehdd`
  warns about it, but that warning is the same size check. The content is all there:
  every such element ends less than a byte of zero fill before the end of its payload,
  and `truehdd` reads the same events. So the parser reads a last element either way and
  flags it (`size_ok = false`), and `verify` says so. That reading is earned per element:
  one past the payload is refused if its bits run out, if more than that fill follows it,
  or if its id has no syntax to ask. An element with another after it has to be right,
  because the next one starts where it ends.
* **Reuse never crosses payloads.** Block 0 of every object always carries a
  full update (status 01 is implied), so differential positions and reuse
  statuses only refer to the previous block of the same object in the same
  payload; the parser needs no state between payloads.
* **Beds come first.** Objects are ordered bed channels, ISF objects, dynamic
  objects. In a dynamic-object-only program with `b_lfe_present` the LFE is
  object 0 and counts as a bed channel (no render info is coded for it).

## Where the standard is silent or reserves a code

Decided in round 6, each with a payload built by hand from the standard
(`crates/oadec-emdf/tests/oamd_r6_standard.rs`); no stream of the corpus has
any of them.

* **Two object elements.** An extended object element is read against the
  first object element, with no other object element between them: that is
  the one `Oamd::object_element` hands out. One that comes after a second
  object element belongs to a set the standard describes only through
  alternate ids (table 27), and is kept as its bytes (`Element::Unknown`, id 5)
  rather than read against objects it was not written for.
* **An extended object element before the object element** has nothing to be
  read against (its syntax counts blocks and asks which objects are active)
  and is kept as its bytes; the rest of the payload is read. It used to refuse
  the payload.
* **`oa_md_version_bits` other than 0.** Clause 5.6.0.1 says the version
  determines the syntax and V1.2.1 defines version 0 alone. Such a payload is
  read with that syntax; `Oamd::version_is_known` says it is not version 0, and
  the size and object-count checks are what would catch a syntax that differs.
  `verify` says so with a warning, `evo.oamd_version` on TrueHD and
  `oamd.version` on the AC-3 family, which fails a stream only at
  `--fail-on warning` or below.
* **`object_size_idx` 3** is reserved by table 17 (PDF page 41: one cell,
  "Reserved", across the three axes) and the syntax reads no bits for it. The
  payload is read on; the size is table 29's default, 0 on every axis, and
  `RenderInfo::size_reserved` says it was not coded (a reused block carries the
  flag). It used to refuse the payload, every other object with it.
* **`object_div_mode` 3** is reserved by table 40. Its six `object_div_code`
  bits are read (clause 5.5.14), so the element stays aligned; the divergence
  of the block reads as 0, not as table 42's value for the code, and the block
  is kept in `ExtendedObjectElement::reserved_divergence` with its code. The
  loss ledger counts it as `reserved-data-dropped`, as it counts the reserved
  size above: once per change of the blocks that carry one, under element 0
  (it used to be counted as a divergence).
* Both reserved codes are said by one `verify` warning, once per payload
  that carries either: `evo.oamd_reserved_value` on TrueHD and
  `oamd.reserved_value` on the AC-3 family. It fails a stream only at
  `--fail-on warning` or below.
* **Position code 63** is not reserved: 63 / 62 is past the wall, and clauses
  5.6.1.1.8 and 5.6.1.1.9 limit the position to 1. What they limit is the sum of
  the code and the step of the extended object element, so 63 with a step back
  can still be the wall, and a differential position (clause 5.6.1.1.12)
  starts from the code as it was sent. Up to 0.21.0 the code itself was limited
  to 62 and nothing said so. `ReservedValues::positions` counts the updates that
  carry it, and the reserved-value warning fires on them. The value is the
  standard's, so the loss ledger has no line for it. None of the 380 object
  streams the outputs are compared on has it (round 19).

Decided in round 7, each with a payload built by hand from the standard
(the tests of `crates/oadec-emdf/src/oamd.rs` and
`crates/oadec-spatial/tests/ledger_known_answers.rs`); no stream of the corpus
is known to have any of them.

* **Reserved trim codes give no value.** Tables 36 and 37 reserve codes 0 to 3
  of `trim_surround` and `trim_height` (+6 to +0.75 dB are table 35's centre
  values, and centre 0 to 3 are values). Such a code leaves `surround_db` or
  `height_db` `None` and is kept in `TrimConfig::surround_reserved` or
  `height_reserved`; `oamd --json` names it in `trim_configs` as
  `"<n>: surround reserved <code>"`. Until round 7 the parser gave them the
  centre table's first four values; no output wrote a trim value then, so no
  file changed with it.
* **`global_trim_mode` 3** is reserved by table 33. The syntax reads no
  configurations for it, as before; it still reads as "not 1" (no trim
  bypass) and is now counted.
* **`object_div_code` 0** is reserved by table 42 (PDF page 53: code 1 is a
  divergence of 0, code 2 the first above it). Coded with `object_div_mode` 2
  it reads as 0, as before, and the block is kept in
  `ExtendedObjectElement::reserved_divergence_codes`.
* **`zone_constraints_idx` 6 and 7** (table 20) are read as given and written
  as all zones, as before, and now counted with the other reserved codes.
* `Oamd::reserved_values` counts all of them beside the two of round 6
  (`trim_codes`, `global_trim_modes`, `divergence_codes`, `zones`) and, since
  round 19, the updates of position code 63 (`positions`, above). The
  `verify` warning that says the reserved values (`evo.oamd_reserved_value`,
  `oamd.reserved_value`) fires on a payload with any of them, once per
  payload. Its text keeps the two counts of round 6 and adds each count of
  round 7 and later that is not 0, for example "0 updates of object_size_idx 3 (table
  17), 0 blocks of object_div_mode 3 (table 40), 1 trim values of a reserved
  code (tables 36 and 37)".
* **The trim element's two `reserved` bits** (clause 5.5.12) are read and kept
  in `TrimElement::reserved`; they were skipped.
* **What a payload carries that nothing reads** is listed by
  `Oamd::unread_elements`: elements of an id table 26 reserves, extended object
  elements kept as their bytes, a second element of an id that is read, an
  element read with an `alternate_object_data_id_idx` other than 0 (table 27),
  padding that is not zero (clause 5.6.4.14: "a sequence of zero bits"), and a
  trim element whose reserved bits are not zero. Every element is either read
  or in exactly one of the first three lists. Three `verify` warnings say
  them, each once per payload that has any, on TrueHD and on the AC-3 family:
  `evo.oamd_unknown_element` / `oamd.unknown_element` (the reserved ids, with
  each element's size and discard flag), `evo.oamd_unread_element` /
  `oamd.unread_element` (the extended object elements kept as their bytes, a
  second element of an id, a reserved alternate id), and `evo.oamd_padding` /
  `oamd.padding` (padding and trim reserved bits that are not zero). Like the
  reserved-value warning, none fails a stream unless `--fail-on warning` or
  below is asked for, and none moves a counter of the verdict.

How the loss ledger counts, by kind, as the known-answer vectors KA-1 to KA-8c
fix it (each a run of payloads counted by hand):

| Rule | Kinds | Vector |
|---|---|---|
| Once per change of a payload-wide value or set, at the payload's first sample, under element 0; a payload without it is a change to "none" (for the warp mode, the trim configurations, the reserved trim codes, `global_trim_mode` 3 and the trim element's two `reserved` bits, a payload without a trim element changes nothing) | `trim-config-dropped`, `warp-mode-dropped`, `unknown-element-dropped`, `alternate-object-data-dropped`, `reserved-data-dropped`, `bed-distribute-dropped` | KA-2, KA-3, KA-4, KA-8, KA-8b, KA-8c |
| On every event, and on an update that is no event when the value appears or changes | `distance-dropped`, `divergence-dropped`, `additional-table-data-dropped` | KA-1 |
| On every event only | `reserved-zone-read-as-all`; in each writer `size-axes-collapsed`, also of an event the DAMF writer has no field for (below) | KA-7, KA-6 |
| On every event at or after the end of the audio, which is not written | `event-beyond-end-dropped`, in a DAMF set and in an ADM file | `r19_events.rs` |
| On every ADM profile block after an object's first whose ramp is not 250, and on each omitted trailing event that changes the ramp to a length other than 250 | `ramp-replaced`, with a histogram by source length | KA-5 and `trailing_ramp_losses_count_only_changes_away_from_250` |

Two counts are decisions (round 7):

* **Each source of reserved data is counted on its own** (KA-4: 2). A payload
  with a reserved size and a reserved divergence mode adds 2: the meaning of
  each field is lost apart, and one count per payload would hide which field a
  change came from. The sources are `reserved_data` with the object element's
  `reserved` bits, `object_div_mode` 3, `object_size_idx` 3, the reserved trim
  codes, `global_trim_mode` 3, `object_div_code` 0, and since round 19
  `oa_md_version_bits` other than 0 and the trim element's two `reserved` bits.
* **A reserved zone is counted on events only** (KA-7: 1). Three updates
  with zone 6 and nothing else changing make one event and add 1: the ledger
  says what the outputs lose, and an update that is no event is written to
  neither. How often a stream carries the zone is what
  `ReservedValues::zones` and the reserved-value warning count.

What the two writers make no event of (round 19, `r19_events.rs`). The timeline
and the renderer are as they were:

* **An update that says again what the output holds.** An update without timing
  that repeats the values in force is no event, and sets the ramp in force to 0.
  The next update with the values and the ramp the output holds differed from
  that 0 alone and was written: in DAMF as an event with a `rampLength` already
  in force, in ADM as one more block. Each writer now compares it with what its
  file holds: the DAMF writer with the last event it took, in the order they
  come, the ADM writer with the event before it in time. With
  `--all-events` this can also leave out a repetition that was asked for, where
  the events are not in the order of time or one lies past the end. What it
  says is in the file already.
* **A change DAMF has no field for.** DAMF has one `size`, so a change of the
  depth or the height alone left an event of an `ID` and a `samplePos`. It is not
  written, and `size-axes-collapsed` counts it as before. `--all-events` still
  writes an update that repeats the state before it, and not this one.
* **An event at or after the end of the audio** is dropped and counted in a DAMF
  set as in an ADM file, and `--metadata-only` drops the ones the set with
  audio does. An event waits until the audio is past it, so the writer of a set
  without audio is told its frames as they pass (`DamfWriter::write_frames`,
  rows of no elements) and its end (`DamfWriter::ends_at`).

The times of an ADM block (`rtime`, `duration`) have five decimals. Since round
20 a `duration` is the written `rtime` of the next block less the block's own,
and that of the last block ends at the written end of the programme, so the
blocks of an object neither overlap nor leave a gap in the text.

What the loss ledger says of the two elements kept as their bytes: the one after
a second object element is `alternate-object-data-dropped`, the one before any
object element `unknown-element-dropped` (it has a syntax and nothing to read it
against; no kind of the ledger names that exactly). `verify` says both under
`evo.oamd_unread_element` of a TrueHD stream and `oamd.unread_element` of an
E-AC-3 one (round 7, above); they also show in the count of
payloads with unknown ids that `oamd` prints, and in the ledger when an object
output is written.

**A bed channel in two bed instances.** Clauses 5.6.0.9 and 5.6.0.10 allow more
than one bed instance and say nothing against two of them carrying the same
channel. A Dolby Atmos master file and a Dolby Atmos master ADM file have one
channel for a bed channel's name, so one instance would overwrite the other:
the DAMF and the ADM writer refuse such a programme before they write anything
(`DamfError::RepeatedBedChannel`, `AdmError::RepeatedBedChannel`). The refusal
is tested at the writers. That a decode of such a stream ends with exit code 2
was read from the code and not run: no stream with two bed instances could be
made without writing an EMDF frame, protection word and all.

Known limits of this parser, kept as they are:

* **`sample_offset_code` 3** is reserved (clause 5.6.2.1) and gives the updates
  of the element no timing; the payload is refused, as before (`oamd.parse` /
  `evo.oamd`).
* **`intermediate_spatial_format_idx` 6 and 7** are reserved (table 11b) and
  give the programme no object count; the payload is refused, as before.
* **Five flag array orders follow an inference.** The general element-0-first
  rule is based on the x and z bits of `ext_prec_pos_presence[]` (above, and
  again on streams Dolby Media Encoder 4.0 writes with `legacy_authoring=0`).
  Mixed render updates have a separately measured bit mapping (above).
* **The order of the bed objects is an assumption.** The objects of a standard
  bed are taken in the order L/R, C, LFE, … (table 12 from index 9 down).
  Clause 5.6.1.1.4 orders the labels "like the array elements, starting with
  bit 0", which can also be read as starting from LFE2. For a non-standard
  bed clause 5.6.1.1.5 says "starting with index 0", and index 0 of table 13
  is LFE2: read to the letter that order starts from LFE2 and ends with L,
  where this reader starts from L. The writer of the
  tests makes the same assumption, so no test of the repository can tell; no
  Dolby stream with such a bed exists to ask.

## Intermediate spatial format

A programme can carry intermediate spatial format (ISF) objects between its
beds and its dynamic objects: signals for loudspeaker positions on stacked
rings, middle (M), upper (U), lower (L) and zenith (Z). What a format is
called, how many channels each ring has and in what order the channels come
is public; where a ring is, and where a channel sits on it, is not. Matrices
that render it to loudspeakers are published for AC-4. `oadec` does not apply
them: no stream with ISF has been found to test them on.

| Source | What it says | What it does not |
|---|---|---|
| ETSI TS 103 420 V1.2.1, 5.6.0.11, table 11b | `intermediate_spatial_format_idx` 0 to 5: SR3.1.0.0, SR5.3.0.0, SR7.3.0.0, SR9.5.0.0, SR7.5.3.0, SR15.9.5.1 (4, 8, 10, 14, 15 and 30 objects); 6 and 7 reserved. The objects in MULZ order, `M1 M2 M3 U1` to `M1 … M15 U1 … U9 L1 … L5 Z1` (notes 1 and 2: "SR" is stacked ring, MULZ the order the signals come in). | Any azimuth, elevation or coordinate. |
| Dolby TrueHD High-Level Bitstream Description (2018), 4.4, tables 17 and 19 | `16ch_intermediate_spatial_format` of the major sync: `010b` BH7.3.0.0 (10 channels), `011b` BH9.5.0.0 (14), `100b` BH7.5.3.0 (15); `000b`, `001b` and `101b` to `111b` reserved. The channels in M.U.L.Z. order, after the loudspeaker feeds and before the dynamic objects; together they are the channels of `16ch_channel_count`. The example: content `0111b`, C and LFE, `010b`, two objects is "C LFE M1 M2 M3 M4 M5 M6 M7 U1 U2 U3 Obj1 Obj2". | Any coordinate. |
| ETSI TS 103 190-2 V1.3.1 (AC-4), 5.10.3 and A.2.1, tables A.25 and A.26 | How AC-4 renders ISF: the signals in MULZ order times a matrix, chosen by the format and the loudspeaker layout. The matrices of all six formats, for ten layouts from 2.x to 9.x.4, are in `ts_103190_tables_part2.c`, in the archive beside V1.1.1. | Any azimuth, elevation or coordinate; a 9.1.6; wide loudspeakers: the fourth pair on the floor of its 9.x layouts is the left and right screen (Lscr, Rscr; A.3, table A.27), not Lw and Rw, so those matrices are not for a 9.1.x of Atmos; whether Dolby's renderers of TrueHD and E-AC-3 use the same matrices. |
| US 9,807,538 B2 (Dolby), figures 4 and 5 | The rings and the BH notation; the channels of a ring "uniformly spread", channel 1 at 0° (front), the rest anticlockwise, azimuth (n − 1)/N · 360°. | Any ring elevation. It is a patent's example ("one form of speaker arrangement"), and its own list for BH9.5.0.1 does not match its counting rule. |
| US 11,322,164 B2 and US 2018/0254047 A1 (Dolby) | The BH notation; channels "may be uniformly distributed"; BH3.1.0.0 "approximately" C, Ls, Rs and zenith. | Any number. |

So `oadec` names the ISF channels and gives their samples, and puts them nowhere:

* `decode` writes the 16-channel presentation with the ISF channels labelled
  `M1` … in MULZ order after the bed; the dynamic objects after them stay
  `obj1` …. WAVE has no speaker bit for an ISF channel, so the channel mask
  is unassigned, as it is for objects.
* `info` names the format and its channels (`ISF SR7.5.3.0 M1 … L3 (15)`),
  and `info --json` gives `sixteen_channel.isf`: index, name, whether the
  value is reserved, channels and labels. A stream without ISF channels has
  no such field.
* `oamd` and `metadata` give the name and the objects of the ISF type of the
  programme (`ISF objects:`), all six of table 11b; the payload parser counts
  thirty objects for SR15.9.5.1 though no 16-channel presentation can carry
  them.
* `oamd --dump` and `emdf --dump` label an object of a bed `bed` and an ISF
  object `isf` (clause 5.6.4.8: beds, then ISF objects, then dynamic
  objects; `b_object_in_bed_or_ISF` holds for the first two). Until round 8
  both dumps labelled an ISF object `bed`.
* DAMF and the Dolby Atmos master ADM profile have no place for them:
  `--isf error` (the default) refuses the output, `--isf drop` writes the beds
  and dynamic objects without them and declares the loss. There is no
  `--isf objects`, and a valid ADM file is no evidence that ISF channels were
  placed or converted without loss.
* The major sync can declare only the three formats of table 19. A stream that
  declares 0, 1 or 5, which TS 103 420 gives to other formats, is read as one
  that declares 6 or 7: it decodes, `info` says
  `ISF 16ch_intermediate_spatial_format 0 (reserved)`, and DAMF and ADM refuse
  it with that name. A major sync whose bed, ISF channels and dynamic objects
  do not come to `16ch_channel_count` is refused by DAMF and ADM by name.
* The audio of a DAMF or ADM output is laid out as the major sync says, an
  element a column, and the metadata finds its element by id. A first Object
  Audio Metadata payload whose elements stand in other columns than the
  major sync's (the major sync says no LFE, and the payload has one before
  its objects) would put the metadata of an element on the audio of
  another: the stream is refused (exit 2), the run naming the first column
  at which the two part. Up to 0.12.0 it was written with a warning. Where
  the first payload comes in the first second of the stream (1200 access
  units), the refusal comes before anything is written, and the pass that
  reads it ahead ends there: it does not look on for the first whole
  payload, which would name nothing for a stream refused. Where it comes
  later, the refusal comes where the decode meets it, and the files already
  begun are removed: nothing is left written. A first payload that cannot say
  what the programme is moves nothing: one without an object element, and one
  with an element that does not fit its declared size and another number of
  elements than the major sync declares. It is counted as an error and passed
  over, with its warp mode and its trims, and the next is the first; `verify`,
  `oamd`, `emdf`, `compare` and every decode judge so. One that does not fit
  its declared size and has as many elements is the first, as encoders write
  one at the start of a segment: damage that keeps the number and changes the
  elements is not told from it. The first payload, whole or
  not, is read ahead as the decode reads it: the pass decodes the units, so
  it stops where the decode stops (a change of the configuration, of the
  channel count or of the channel assignment) and never judges a payload
  after such a change against the major sync before it. The search for the
  first whole payload, whose warp mode and trim configurations
  `--warp-mode stream` and `--trim-mode stream` (the defaults) name, is not
  held to that second: past it the pass parses the units without decoding
  them, to the end of a file, and stops at a change to another layout, as
  it did up to 0.12.0. A stream read from standard input is read ahead from
  the units held for its decode, which takes them after the pass, and is
  judged as a file of it is; the whole payload is looked for in its first
  64 MiB (`docs/streaming.md`). A payload that agrees with the major sync column
  for column, with more elements or fewer after them, is written, with the
  warning that the two differ. The events of an element after the major
  sync's have no column: they are counted and left out, as a render leaves
  them out, and the run says how many and of which ids (exit as before). Up
  to 0.12.0 DAMF wrote them for an id its header does not have.

The streams `crates/oadec-cli/tests/cli_isf.rs` writes with `oadec-synth`
(SR7.3.0.0 alone and with C, LFE and two objects, SR9.5.0.0 with LFE and an
object, SR7.5.3.0 with LFE) decode to the samples they were written from;
`truehdd` gives the same samples of the 16-channel presentation. FFmpeg's
decoder reads no 16-channel presentation, and Dolby's decoder, without an
Evolution frame of object metadata in the stream, gives two channels; neither
was a check of these.

## Timing

`md_update_info` carries `sample_offset` (0, a table value 8/16/18/24, or 5
bits) and one `block_update_info` per update block (`block_offset_factor:6`,
`ramp_duration`). Per clause 5.3 the start of update `n` is `sample_offset + 32
· block_offset_factor_n` samples after the first sample the payload applies to;
the interpolation to the new values takes `ramp_duration` samples. Every stream
of the corpus uses one block per payload with `block_offset_factor` 0 or 1 and,
but for a few updates, `ramp_duration` 1536 (the codec frame), one payload per
1536 samples, `sample_offset` cycling through 0, 8, 16, 24.

In 96 kHz TrueHD, these timing fields count 48 kHz samples: Reference Player
4.3 applied them so on 96 kHz streams written for the measurement. Dolby's
encoders refuse a 96 kHz master, and all 103 Atmos TrueHD tracks of the library
are 48 kHz, so no stream an encoder made was measured. From the
access unit's first PCM sample, add the container's local sample offset
rounded down to an even sample, then twice `sample_offset` and 64 samples
per block offset step. The ramp takes twice `ramp_duration` PCM samples.
An 88.2 kHz stream also has 80 samples per access unit, so the decoder
uses the same conversion from its 44.1 kHz base clock (not measured).
For 176.4 and 192 kHz the decoder continues to use local samples (not
measured). The `oamd --json` and `emdf --json` timing fields report the
encoded units.

## What a library carries

Six films say little about what a writer will ever meet, so
`tools/metadata_census.py` read the head of all 1 446 Dolby tracks of a library:
277 object tracks, 144 TrueHD and 133 E-AC-3
(`docs/audit/evidence/metadata-bridge-2026-11-09/01-metadata-census.json`).

| Field | Where it is found |
|---|---|
| Trim element | 130 of 133 E-AC-3, **0 of 144 TrueHD** |
| `warp_mode` | normal 78, warping 28, Lo/Ro 24, Pro Logic IIx 0 |
| Explicit trim configurations | 2 |
| Extended object element | 1, a TrueHD stream |
| Snap, screen reference, object gain, size, additional table data, alternate object data, `bed_chan_distribute`, unknown elements | 0 |
| Element ids 3 and 4 (reserved in table 26) | 0 |

A head is a sample: a field that first appears later is not counted. In round 18
every payload of 211 whole tracks was read, 106 TrueHD and 105 E-AC-3 JOC, 54.7
million payloads:

| Field | TrueHD, 106 tracks | E-AC-3 JOC, 105 tracks |
|---|---|---|
| Parse errors | 0 | 0 |
| An element whose declared size is not what it holds | 523 payloads in 37 tracks | 0 |
| Trim element | 0 | 104 |
| `warp_mode` | none | normal 79, Lo/Ro 17, warping 8; no track changes it |
| Explicit trim configurations | 0 | 2 |
| Extended object element | 1 | 0 |
| Inactive objects | 7, in 6 to 43% of their updates | 0 |
| `ramp_duration` other than 1536 | 840 updates in 97 tracks | 0 |
| Gain, size, snap, zones, screen reference, differential positions, several blocks to a payload, additional table data, alternate object data | 0 | 0 |

Beside these, in the survey of the first part of 1 446 tracks above, the E-AC-3
tracks carry EMDF payloads 1 (programme loudness, 372 tracks) and 2 (programme
information, 140); `oadec emdf` reads both, and `docs/dolby-tools.md` says what
they are worth.

## What an encoder writes

The streams Dolby's encoders made of 51 authored scenes, each five ways
(`tools/interop.py`; `docs/dolby-tools.md`, *A matrix of round trips*), say the same
as the library of the fields above and add what a library cannot: what went in.
None of 269 streams, and none of the 66 of the probes beside them, carries an
object gain, a size, a lock or a zone, though the masters of 35 of the 51 rows
said one of them of an object, as 27 of the 33 probes did: the encoder renders the
lock, the zone and the size and drops the gain (`docs/dolby-tools.md`, *What the
encoders do with what a master says of an object*). The programme is an LFE and
dynamic objects in every stream. Every E-AC-3 stream has the trim element and no
TrueHD one has; an E-AC-3 payload has a sample offset of 0 and a block offset
factor of 0 where a TrueHD one goes round 0, 8, 16 and 24 with a factor of 0 or 1;
and a ramp is 1536 samples but for one shorter one in 6 E-AC-3 streams of 51 and in
49 TrueHD ones of 51.

## What the corpus exercises

| Whole TrueHD stream | Payloads | Objects | Elements | Notes |
|---|---:|---:|---|---|
| 1 | 157,763 | 1 LFE + 11 | object only | one 32-sample ramp at the start |
| 2 | 177,988 | 1 LFE + 15 | object only | |
| 3 | 186,209 | 1 LFE + 11 | object only | first element size wrong |
| 4 | 244,157 | 1 LFE + 11 | object only | one 1472-sample ramp |
| 5 | 333,078 | 1 LFE + 11 | object only | one 480-sample ramp |
| 6 | 244,951 | 1 LFE + 13 | object only | |

All updates of these six are full (no reuse, no differential positions, no
inactive objects, no snap, no zone constraints, no screen reference, no
distance, no trim or extended elements). [The whole tracks of the
library](#what-a-library-carries) add inactive objects, an extended element and
trims. The other paths are covered by payloads written for the tests only.

## Oracles

The Dolby Reference Player's `--metadata-directory` writes a CSV of bitstream
and presentation information (DRC gains, presentation types, element counts)
but no per-object metadata, so it cannot check positions or gains. The
cross-checks for the object metadata are therefore truehdd's `.atmos.metadata`
events and the round trips through the Dolby encoder (see the DAMF notes).
The presentation types it prints ("Downmix of 6-channel presentation",
"Independent") match `oadec info`.

## Field by field: what reaches DAMF and ADM

*Round 5 (P3). It says what oadec writes and what the loss ledger says of it;
the ledger was completed in this round, and no file oadec writes changed with
it. "Not measured" means no evidence file of this repository answers the
question.*

Eight questions per field: how the bitstream carries it; whether oadec parses it
right; whether the programme model (`crates/oadec-spatial/src/program.rs`) keeps
it; whether DAMF can carry it and whether the ADM profile (Dolby Atmos Master ADM
Profile v1.0, `docs/audit/evidence/adm/01-spec-extracts.json`) can; what Dolby's
tools do with it; whether the loss can be avoided or is a limit of the format;
and whether the ledger (`crates/oadec-spatial/src/loss.rs`, `--loss-report`,
`docs/schemas/loss-report.schema.json`) reports it. Line numbers are of the
commit that last changed this section; `oamd.rs` is
`crates/oadec-emdf/src/oamd.rs`, the others are in `crates/oadec-spatial/src/`.
"Kept beside" is `Extras`, the timeline's `extras`, `trim` and
`bed_chan_distribute`: what the outputs do not write, held for an output that
can, and never part of the decision whether an update is an event.

| Field | Bitstream (TS 103 420) | Parsed | Model | DAMF | ADM | Dolby tools | Avoidable? | Ledger |
|---|---|---|---|---|---|---|---|---|
| Position, extended precision | `object_render_info` 6+6+1+4 bits or a 3-bit differential; `ext_prec_pos` steps in element 5 | yes, `oamd.rs:619-640`, steps `oamd.rs:984-992`; the bit order of `ext_prec_pos_presence` measured (above) | `ObjectState.pos`, `program.rs:299` | `pos`, exact (`damf.rs:503`) | cartesian X/Y, Z omitted at 0 (`adm.rs:851-860`) | what sounds alone comes back at its place, 296 of 296 (`dolby-tools.md`, *A matrix of round trips*) | nothing is lost | nothing to report |
| Distance | `b_object_distance_specified`, at infinity or `distance_factor` (table 15) | yes, `oamd.rs:641-648` | kept beside (`Extras.distance`, `program.rs:415`), not in the state | no key known | `absoluteDistance` shall not be used | not measured of a bitstream; the ADM field changed nothing in round 10 (`dolby-tools.md`); no stream of the library or of the 269 encodes carries one | profile limit; BS.2076 has `absoluteDistance`, outside the profile, and no public source turns a `distance_factor` into metres | `distance-dropped` (unrepresentable), `program.rs:817`, per event and per change |
| Divergence | element 5 `object_divergence`, tables 41/42 | yes, `oamd.rs:938-973`; mode 3 (reserved, table 40) reads as 0 and is kept in `reserved_divergence` (above) | kept beside (`Extras.divergence`) | no key known | `objectDivergence` shall not be used | not measured of a bitstream; the ADM field changed nothing in round 10 (`dolby-tools.md`) | profile limit; BS.2076 has `objectDivergence` | `divergence-dropped` (unrepresentable), `program.rs:826` |
| Trim configurations | trim element, `global_trim_mode == 2`, nine configurations | yes, `oamd.rs:845-877` | kept beside (`Timeline.trim`, `program.rs:479`) | trim keys accepted, encoder output unchanged in every layout tried (`02-damf-key-probe.json`) | no field | `atmos_info` reports auto trims whatever the set says in the layouts tried then; of the nested `trimMode` form it reports the set (round 10) | a format limit as far as measured; round 7 (M8.3) found the nested `trimMode` form read, and `--trim-mode stream` writes the trims, balances and disabled configurations in it, of E-AC-3 and, since round 10, of TrueHD (below); since round 10 the default, `--trim-mode none` writes none | `trim-config-dropped` (unrepresentable), once per change, `program.rs:846-862`; with `--trim-mode stream` (the default since round 10), only what the output does not carry, of mode 1 or 2 (below) |
| Trim bypass | `b_disable_trim_per_obj`, or `global_trim_mode == 1` | yes, `oamd.rs:879-887` | `trim_bypass`, `program.rs:697-703` | `trimBypass`, exact (`damf.rs:486-493`, `damf.rs:518-525`), but on the one authored scene asked the encoders did not read it: `trimBypass: true` on every object leaves the E-AC-3 JOC stream byte-identical to the control and the TrueHD stream without a per-object disable (round 5, `p3.json`) | no field in the profile's `axml`; Dolby's ADM reader takes it from `dbmd`, whose bytes oadec copies from a fixed conversion and does not set (field names in Dolby's own tool messages; the byte layout not measured) | read by neither encoder on that scene (DAMF column); other scenes and rates not tried | profile limit in ADM; in DAMF a limit of what the encoders read | `trim-bypass-dropped` (profile reduction): objects `adm.rs:973`, the first state of a bed channel `adm.rs:535` |
| Gain | `object_gain`: 0 dB, mute, 6-bit dB, or the previous object's | yes, `oamd.rs:521-531` | `gain`, exact | `gain` in dB | as Dolby's converters write it, ten decimals of the float32 factor (`adm.rs:844`) | the encoders drop it; the Conversion Tool carries -6 dB as `0.5011872053` (`adm-remediation-dolby.json`) | nothing lost by oadec | nothing to report |
| Gain ramp | `ramp_duration` (table 25) or 11 bits | yes | `ramp`, exact | `rampLength`, exact | 250 samples after the first block (profile table 11), or the source with `--adm-interpolation real` (outside the profile) | Dolby's converters write 0 then 250 (`adm-dolby-reference.json`, S1) | profile limit | `ramp-replaced` (profile reduction) with the source lengths, `adm.rs:833` |
| Importance | `object_priority`, 5 bits or 1.0 | yes, `oamd.rs:532-538` | `importance`, exact | `importance` | only the inactive marker `<importance>0</importance>` | the Conversion Tool writes none on active objects (S3) | profile limit | `importance-omitted` (profile reduction): active objects `adm.rs:967`, the first state of a bed channel `adm.rs:528` |
| Size, three axes | `object_size_idx` 1 (one value) or 2 (three); 3 is reserved | yes, `oamd.rs:655-673`; 3 reads as 0 and sets `size_reserved` | three axes, `program.rs:310` | one `size`, the width (`damf.rs:514`) | `width`=`depth`=`height` of the width (`adm.rs:862-866`); the profile requires the three equal | the encoders render a size into elements; the Conversion Tool writes the same triple and `diffuse 1`; a three-axis size: not measured | DAMF: format limit; ADM: profile limit, three axes outside it | `size-axes-collapsed` (approximation), both writers, per event |
| Screen reference | `b_object_use_screen_ref`, `screen_factor` 3 bits, `depth_factor` table 16 | yes, `oamd.rs:675-684` | as `screen_factor` (0 when absent) and `depth_factor` (0.25 when absent), `program.rs:402-403`, and the flag itself kept beside (`Extras.screen_ref`); a coded `screen_factor` is never 0, so the two agree | `screenFactor`, `depthFactor` (`damf.rs:530-545`), but on the one authored scene asked the encoders did not read them: `screenFactor` 0.5 or 1.0 with `depthFactor` 1.0 on every object leaves the E-AC-3 JOC stream byte-identical to the control and the TrueHD stream without a screen-referenced update (round 5, `p3.json`) | `screenRef` shall not be used | read by neither encoder on that scene (DAMF column); other scenes and rates not tried; no stream carries one | ADM: profile limit; DAMF: written, and lost at the encoder | ADM: `screen-reference-dropped` (profile reduction), `adm.rs:970`; DAMF: nothing; the file carries it, the encoders drop it (a DAMF kind is proposed, not added) |
| Snap | `b_object_snap` | yes, `oamd.rs:685` | `snap` | `snap` | `channelLock` 1 (`adm.rs:869`) | the encoder renders the lock into a place (`dolby-tools.md`, *What the encoders do*) | nothing lost | nothing to report |
| Zones 0 to 5, elevation | `zone_constraints_idx` 3 bits (table 20), `b_enable_elevation` | yes, `oamd.rs:651-654` | `zones`, `elevation` | `zones` by name, `elevation` | zone rectangles of profile tables 12 and 13 (`adm.rs:875-888`) | the encoder renders a zone into places; the Conversion Tool's zones agree (harness C17) | nothing lost | nothing to report |
| Zones 6 and 7 | reserved values of table 20 | read as given | kept as 6 or 7 | written `zones: all` (`program.rs:288`) | an empty `<zoneExclusion>`, or only the elevation zones (`adm.rs:875`) | not measured | a reading of a reserved value | `reserved-zone-read-as-all` (approximation), per event, `program.rs:839` |
| Warp mode | trim element `warp_mode`, 2 bits | yes, `oamd.rs:845` | per payload, `program.rs:709-715` | `warpMode` of the stream by default since round 10 (`--warp-mode stream`; of a TrueHD stream that of its first whole payload, below; `none` names none, as before) | `dbmd` segment 9 byte 152, the stream's by default, as in the DAMF header | measured: `02-damf-key-probe.json`, `03-warp-roundtrip.json`, `04-warp-render.json` (`dolby-tools.md`, *The warp mode*) | kept by default (round 10) | `warp-mode-dropped` (approximation), once per change, `program.rs:713` |
| ISF | `content_description` bit 1, `intermediate_spatial_format_idx` (table 11b) | yes, `oamd.rs:323-329` | counted (`Program.isf_objects`), no position: `program.rs:757-767` | none: refused, or left out with `--isf drop` | none: likewise | none | not avoidable: no public source places an ISF channel (above) | `isf-dropped` (declared loss, exit 4), `damf.rs:254`, `adm.rs:398` |
| `dbmd` chunk | not in OAMD; ADM only | n/a | n/a | n/a | segment 7 constant; segment 9 tool names, bed mask and warp mode; segment 10 channel flags; the rest copied from a Dolby conversion (`dbmd.rs`) | learned from two Conversion Tool outputs; the meaning of the copied bytes is not public | unknown (UNK) | not a ledger matter; no byte is made up |
| `additional_table_data` | per object info block, `b_additional_table_data_exists`, 4-bit size and bytes | yes, `oamd.rs:775-780` | no | no place | no place | not measured; census 0 | format limit | `additional-table-data-dropped` (unrepresentable), as the distance is: on an event and when the bytes appear or change, not when a payload restates them; beds and objects by element id (`program.rs:803`), ISF objects by their index in the ISF, as `isf-dropped` names them (`program.rs:764`) |
| Alternate object data | `b_alternate_object_data_present`, `alternate_object_data_id_idx` per element | yes, `oamd.rs:1149-1153` | no: the first object, trim and extended elements are read (`oamd.rs:1243-1267`), the others are not; an extended element after a second object element is kept unread (above) | no place | no place | not measured; census 0 | format limit | `alternate-object-data-dropped` (unrepresentable), once per change of the set not read, and when the element read is itself an alternate set (an `alternate_object_data_id_idx` other than 0), `program.rs:910` |
| Elements 3, 4 and reserved ids | `oa_element_id_idx` without a syntax here: 0, 3, 4 and 6 to 15, all reserved in table 26 (PDF page 46) | kept as bytes, `oamd.rs:1064`, `oamd.rs:1069-1081` | no | no place | no place | not measured; census 0 | format limit | `unknown-element-dropped` (unrepresentable), once per change of the ids, `program.rs:914` |
| `b_bed_chan_distribute` | programme assignment, with beds | yes, `oamd.rs:293` | kept beside (`Timeline.bed_chan_distribute`, `program.rs:483`), not in `Program`, whose equality refuses a payload of another programme | `bedDistribution` accepted, encoder output unchanged (`02-damf-key-probe.json`, on a set whose bed is the LFE alone, so not conclusive) | no field | see DAMF | a format limit as far as measured | `bed-distribute-dropped` (unrepresentable), once per change when set, `program.rs:1005` |
| `reserved_data`, object element `reserved` | `content_description` bit 3, 4-bit size and bytes; 5 reserved bits | yes, `oamd.rs:337-340`, `oamd.rs:723-727` | no | no place | no place | census 0 | format limit | `reserved-data-dropped` (unrepresentable), once per change when present, `program.rs:919` |

None of the committed fixtures carries a field of the last six rows, nor a bed
channel whose first importance is not 1 or whose trim is bypassed: their loss
reports (`crates/oadec-cli/tests/loss-golden/`) say what they said before, and
`crates/oadec-spatial/tests/ledger_completeness.rs` builds a payload for each.

A DAMF `pos` is written as the shortest decimal that reads back to the same
32-bit float (`0.96774197`), a whole number without a point. A writer that
prints the value in double precision (`0.967741935483871`, truehdd 0.7.1)
writes the same position: the two agree within 1e-6, far inside a step of
the coded grid (TS 103 420 V1.2.1 clause 5.6.1.1), and Dolby Encoding Engine
6.5.4 took sets of both (round 10).

### The order of a DAMF bed

*Round 8, M9.23 (`docs/audit/evidence/round-8-2026-12/m9-metadata.json`).*
A DAMF set writes its bed conformed by default: the ten
channels of 7.1.2, silent where the stream has none, and every other bed
channel the stream codes. Each keeps its id (`program::bed_channel_id`: 0 to
9 for the ten of 7.1.2, 130 up for the others). They are written, in the
header and in the audio, in the order Dolby's encoder takes
(`program::DAMF_BED_ORDER`): L R C LFE Lss Rss Lrs Rrs Lfh Rfh Lts Rts Lrh Rrh
Lw Rw. Before round 8 the ten of 7.1.2 came first, so Lfh and Rfh came after
Lts and Rts; Dolby Encoding Engine 6.5.4 refused such a set of a 16-channel bed
("Bed channels not in SMPTE/ITU order") and took the same bed in its coded
order. Only a bed with Lfh and Rfh is written in another order than before; a
bed of 7.1.2 or less, and any bed without them, is written as it was.

The order is also that of tables 12 and 13, in which the parser lists the
channels of a bed, so `--no-bed-conform`, which writes the coded channels as
coded, gives the same order for one bed instance. LFE2 is last, where those
tables put it and where the conformed bed had it before. That place is not
measured: no bed put to Dolby's encoder had an LFE2, so it is an assumption
that the encoder takes it there. The ids are unchanged: the encoder took the
coded order with Lfh and Rfh (130, 131) before Lts and Rts (8, 9). An ADM
BWF file is not affected: the profile has no label above 7.1.2, and a bed
with one is refused (*The ADM profile guard*).

`scBedConfiguration` in the header lists the id of every bed channel the set
writes, so a conformed bed declares the ten of 7.1.2 and its other channels
(`[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]` for a stream that codes the LFE alone), and
`--no-bed-conform` the coded ones (`[3]`). truehdd 0.7.1 conforms the bed and
lists the coded ids. Measured in round 10 on one set written both ways:
`atmos_info` of the Dolby Reference Player read the same bed and objects
from both, and Dolby Encoding Engine 6.5.4 encoded both to streams that
decode to the same audio and metadata.

oadec writes bed channels past 7.1.2 (Lw and Rw among them) into the set, but
Dolby's encoder drops the audio of those channels without refusing the set
(`docs/dolby-tools.md`, *What the tools read of a bed past 7.1.2*). Do not
encode such a set and expect the wide channels in the stream.

### Trim configurations on request

*Round 8, WP4; the M9 rows cited here are in
`docs/audit/evidence/round-8-2026-12/m9-metadata.json`.*
`decode --format damf --trim-mode stream` writes the trim
configurations the first payload of an E-AC-3 stream declares as a
`trimMode` block of the presentation: those of a trim element of
`global_trim_mode` 2 (table 33), and for mode 1 (trims disabled) the nine
configurations disabled. Since round 10 this is what a set does without the
option, of every codec (of a TrueHD stream, below). `--trim-mode none` writes
what the option's absence wrote before: the set has no `trimMode` and every
configuration set of mode 2 is counted as dropped, once per change. Line
numbers in this section are of
`crates/oadec-spatial/src/` (`program.rs`, `damf.rs`).

The form is the one Dolby's encoder was measured to read (round 7, M8.3,
`docs/audit/evidence/round-7-2026-11/m8-trim-extprec.json`): under the
presentation, `trimMode:`, one entry per configuration by name, its fields
under it. Nine masters with a centre trim in one configuration each came back
as a trim element carrying it at index `3 * heights + surrounds`, so the
configuration at index `i` is named by `i % 3` surrounds and `i / 3` heights,
each `No`, `Some` or `Many` (`NoSurroundsNoHeights` … `ManySurroundsManyHeights`).
The entries are written in index order.

| Of a configuration | Written | Why |
|---|---|---|
| `b_default_trim` 1 | nothing | the masters wrote none for a default configuration |
| `b_disable_trim` 1 | `autoTrim: false`, and nothing else | the form Dolby's encoders read for a disabled configuration, nine of them for mode 1 (round 8, M9.21 B); trims a disabled configuration also gives are not written |
| `trim_centre`, `trim_surround`, `trim_height` | `centerTrim`, `surroundTrim`, `heightTrim`, in dB (tables 35, 36 and 37) | The TrueHD encoder wrote code 14 from a master with -16 dB centre trim (M8.3). The published text gives -16 dB for that code. The reference player applies -15 dB to measured surround and height trims, so oadec decodes code 14 as -15 dB for all three fields. The measured centre bed level stayed the same for every code tried. Code 15 is -36 dB as published: as a surround and as a height trim the player applied that value, to 0.0062 dB on objects (up to 0.014 dB in a later exam of round 16) and 0.0012 dB on bed channels (5.1, 5.1.4, 7.1.4 and 9.1.6; `docs/audit/evidence/round-16-2026-12/documentation-measurements.json`). As a centre trim it is not measured. The other codes use the published tables. Both encoders were measured to carry -3 and -4.5 dB surround and -6 dB height trims (M8.3 and M9.21 B). The TrueHD encoder also carried centre trims from -0.75 to -12 dB. The E-AC-3 JOC encoder dropped the centre trim in M8.3 and M9.21 B. |
| the top/bottom and listener balances | `frontBackBalanceOverheadFloor`, `frontBackBalanceListener`: the 4-bit amount `a` as `(a + 1) / 16`, negative when the sign bit is 0 | the names, scale and sign Dolby's encoders read (M9.21 B: +0.5, -0.5, +0.25 and -0.75 came back exactly); the other amounts are clause 5.5.12's, **from the standard, not measured by Dolby** |
| a reserved surround or height code (tables 36 and 37, codes 0 to 3) | nothing | it gives no value |

The DAMF writer records explicit trim values in dB, including either -15
or -16 when supplied directly. The `atmos-author` scene accepts object
gain in dB and has no trim configuration input. ADM reports custom trim
configurations in the loss ledger.

A configuration left with nothing to write is written as the default, that
is not at all, and a set with none writes no block. The writer and the
timeline name the same set (`program::written_trim`, at most the nine of
`TRIM_CONFIGS`, `program.rs:699-734`).

**First payload.** The header is written when the sink opens, so the set is
the one the first payload declares. A stream whose configurations change
part way keeps the first set in the header; the payloads after it are
counted against it.

**What is counted with `--trim-mode stream`** (`program.rs:846-856`). The
timeline compares what each payload declares (`program::declared_trim`: mode
2's configurations, mode 1's nine disabled, nothing for modes 0 and 3) with
what the header carries (`carries_declared`), each time the declaration changes
(`last_declared`). A payload whose configurations are exactly what was written
has lost nothing. A change to another set, to a set with something the header
does not write (a reserved surround or height code, or a configuration with
nothing present, which is written as the default), or from the written set to
mode 0 or 1 is counted once as `trim-config-dropped`. A change back to the
written set counts nothing; a change back to a set the header does not carry
counts again. Under a header of set `A`, the payloads `A`, mode 0, `A` count
one; `A`, `B`, mode 0, `B` count three. A mode-0 payload under a header that
writes no block has lost nothing. This rule is that of `--trim-mode stream`,
the default of DAMF since round 10. With `--trim-mode none`, and in ADM, the
count is the one before round 8, once per change of a mode-2 set
(`program.rs:857-862`).

The E-AC-3 object output opens its sink with the first payload it decodes and
writes its set. The TrueHD object output, since round 10, writes the set of
the stream's first whole payload: the first usable one whose elements all fit
their declared sizes, the payload `--warp-mode stream` reads its mode from. The
first payload of a segment can be a stale one cut short, and is skipped. When
no payload fits, a note says so and no block is written; a whole payload
without a trim element declares no set, and none is written, with nothing to
say. A TrueHD stream's set was measured through a DAMF set and Dolby's TrueHD
encoder again (round 10): a master with three configurations (trims and both
balances in one, one disabled, a surround and height trim in a third) and
`warpMode: normal`, encoded by DEE 6.5.4 `dee_dthd_encoder` with
`legacy_authoring=0`, decoded by `decode --format damf --trim-mode stream
--warp-mode stream`, gave the master's block back line for line; `atmos_info`
reports the three configurations and the mode from that set, and the set
encoded again gives a stream whose 63 payloads declare the same three
configurations and mode as the first encode's 63. That stream is the fixture
`trims/authored-scene-trims.thd` of the CLI tests, whose set
`tests/cli_trim_mode.rs` holds. None of the 144 TrueHD streams of the library
census (*What a library carries*) has a trim element, so the option, the
default since round 10, changes no set of theirs.

Of a TrueHD stream, `--warp-mode stream` (the default since round 10) reads the
warp mode, before the sink opens, from the same first usable payload whose
elements all fit their declared sizes (the mode Dolby's TrueHD encoder writes
into every payload, round 8, M9.20): the first payload of a segment can be a
stale one cut short, and is skipped. When no payload fits, or the first whole
one has no trim element, no mode is written, and a note says so where `stream`
was asked for. An ADM BWF file has no place for trim configurations, and a
sample output none: both are refused, before a directory is made. A TrueHD
stream read once, from standard input, looks for that payload in its first 64
MiB only (`docs/streaming.md`, *Object outputs from standard input*). No stream
of the round-8 regression corpus (127 streams) has a trim element of
`global_trim_mode` 1 or 2, so none of their sets changes with the option.

### The ADM profile guard

The profile allows 128 channels (`MAX_CHANNEL_COUNT`), 118 objects (table 17)
and "123 XML element instances" (`MAX_ELEMENT_COUNT`: 118 objects and five
DirectSpeakers sets). The writer refuses more than 118 objects and more than
128 tracks before it writes a byte (`adm.rs:418-430`), and writes one bed object
and one pack per object, so a file it makes has at most 119 `audioObject` and
`audioPackFormat` elements. `adm::profile_overruns` (`adm.rs:131`) counts the
written `axml` chunk (`adm.rs:572`) and names whatever exceeds a limit on stderr,
after the loss lines (`adm: profile limit: …`); it changes neither the file nor
the exit code, and no file written today has a line. Which elements
`MAX_ELEMENT_COUNT` applies to is in a table of the profile that the extracts
this repository holds do not have: the guard counts `audioObject` and
`audioPackFormat` against 123 and the channel-level elements against 128, read
from the wording and **not verified against the profile's text**.

### Known limits

What these parts of round 5 do not do, said so that no one reads more into them:

- **An event store that fails is heard of when it is asked.**
  `AdmWriter::push_event` has no result to give, so the writer keeps the first
  error of its store: `finish` returns it, and `events_error` gives it before.
  The command asks after every event. It keeps 4 MiB of events in memory and
  the rest in a temporary file beside the output, which is gone however the
  run ends (a killed run leaves it on a file system that can neither delete a
  file with its last handle nor take the name of an open one away).
- **The profile guard reads the chunk seven times**, once per kind of element
  it counts and once for the `Objects` channel formats (`adm.rs:112-156`). It
  runs once per file, after the chunk is written, on a string the writer
  already holds; its cost on a feature-length chunk has not been measured.
- **`Timeline.trim` is what the last trim element said.** It changes only when a
  payload carries a trim element. A payload without one leaves it as it was,
  and a stream without trim elements leaves it `None`. It is the
  configurations last seen, not a statement that they still hold.
- **Which elements `MAX_ELEMENT_COUNT` limits** is read from the profile's wording,
  not from its table (above).

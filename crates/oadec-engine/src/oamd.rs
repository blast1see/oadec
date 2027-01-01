//! `oadec oamd`: parse every Object Audio Metadata payload of a TrueHD, AC-3
//! or E-AC-3 stream, tally what they contain and optionally dump them.
//!
//! TrueHD carries the payloads in the Evolution frames of its access units,
//! E-AC-3 in the EMDF containers of its frames' skip fields, which are found by
//! the walk `oadec emdf` makes. Both are reported in one shape, with a frame
//! standing where an access unit stands.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::time::Instant;

use anyhow::Result;
use oadec_emdf::container::{self, Container, PAYLOAD_ID_OAMD};
use oadec_emdf::oamd::{
    Distance, Element, Gain, ISF_RINGS, Oamd, ProgramAssignment, Status, TrimConfig,
    isf_object_names,
};
use oadec_spatial::PayloadCheck;
use oadec_truehd::{AccessUnit, ExtraKind, StreamConfig};
use serde::Serialize;

use crate::source::Source;
use crate::{emdf, input};

/// Options of the command.
#[derive(Debug, Clone)]
pub struct Options {
    /// Machine-readable summary.
    pub json: bool,
    /// Dump the first `n` payloads in full.
    pub dump: Option<usize>,
}

/// What a pass over the payloads found.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OamdSummary {
    /// Access units of a TrueHD stream, syncframes of an AC-3 or E-AC-3 stream.
    pub units: u64,
    pub units_with_oamd: u64,
    pub payloads: u64,
    pub parse_errors: u64,
    pub first_error: Option<String>,
    /// Payloads whose trailing padding was not all zero.
    pub padding_nonzero: u64,
    /// Elements padded by eight bits or more (a sign of a misread element).
    pub padding_long: u64,
    /// Elements whose declared size is not theirs.
    pub size_mismatches: u64,
    /// Sync lost and found again inside the stream: the sync errors of the walk
    /// over AC-3 and E-AC-3 syncframes, the resynchronisations of the TrueHD
    /// extractor. The first lock is not one.
    pub sync_errors: u64,
    /// Bytes the framing skipped: before the first unit, where sync was lost,
    /// and on AC-3 and E-AC-3 a last syncframe cut short. `verify` counts them.
    pub skipped_bytes: u64,
    /// TrueHD: bytes at the end of the file that formed no access unit.
    pub trailing_bytes: u64,
    /// AC-3 and E-AC-3: syncframes whose CRC failed.
    pub crc_failures: u64,
    /// Units that did not parse far enough to reach their metadata: access
    /// units that failed to parse, or syncframes that did not parse as far as
    /// their skip fields.
    pub unparsed_units: u64,
    /// Containers that did not open: an EMDF container in the skip fields, or
    /// the container of an Evolution frame.
    pub container_errors: u64,
    /// Failed checks of the TrueHD extra-data block that carries the metadata:
    /// header parity, padding, a length past the access unit, the Evolution
    /// parity byte. `verify` makes the same checks.
    pub extra_data_faults: u64,
    pub container_sample_offsets: BTreeMap<u32, u64>,
    pub object_counts: BTreeMap<usize, u64>,
    pub element_ids: BTreeMap<u8, u64>,
    pub blocks_per_payload: BTreeMap<usize, u64>,
    pub sample_offsets: BTreeMap<u16, u64>,
    pub block_offset_factors: BTreeMap<u8, u64>,
    pub ramp_durations: BTreeMap<u16, u64>,
    pub basic_status: BTreeMap<String, u64>,
    pub render_status: BTreeMap<String, u64>,
    pub differential_positions: u64,
    pub inactive_updates: u64,
    pub distances: BTreeMap<String, u64>,
    pub screen_referenced: u64,
    pub snapped: u64,
    pub zone_constraints: BTreeMap<u8, u64>,
    pub additional_table_data: u64,
    /// Gains other than 0 dB, by decibel value written as a string; see
    /// [`oadec_emdf::oamd::GainSizeCounts`] for why the two are asked about
    /// together and why a mute is counted apart.
    pub object_gains_db: BTreeMap<String, u64>,
    /// Mutes, counted apart because an inactive object's default *is* a mute.
    pub muted_updates: u64,
    /// Updates carrying a non-zero `object_size`.
    pub sized_updates: u64,
    /// The first units carrying each of the two, capped, so a clip can be cut
    /// from one if anything ever does.
    pub first_gain_units: Vec<u64>,
    pub first_size_units: Vec<u64>,
    pub payloads_with_trim: u64,
    /// `warp_mode` of each trim element.
    pub warp_modes: BTreeMap<u8, u64>,
    /// `global_trim_mode` of each trim element.
    pub global_trim_modes: BTreeMap<u8, u64>,
    /// Trim configurations that say something, by configuration index and
    /// content. A configuration left at its default is not counted.
    pub trim_configs: BTreeMap<String, u64>,
    /// Trim elements that disable trims for chosen objects.
    pub per_object_trim_disables: u64,
    /// Payloads declaring alternate object data.
    pub alternate_object_data: u64,
    pub payloads_with_extended: u64,
    pub payloads_with_unknown_elements: u64,
    /// That of the first payload an object decode can use.
    pub program: Option<ProgramSummary>,
    /// Which that is.
    #[serde(skip)]
    check: PayloadCheck,
    /// Payloads whose programme does not have the elements of the first.
    pub program_changes: u64,
    /// What the text calls a unit: "access unit" in TrueHD, "frame" in
    /// E-AC-3. The JSON has the same shape for both.
    #[serde(skip)]
    pub unit_word: &'static str,
}

/// The program assignment as first seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProgramSummary {
    pub dyn_object_only: bool,
    pub beds: Vec<Vec<String>>,
    pub isf_index: Option<u8>,
    /// The name of the ISF type and its objects in MULZ order (TS 103 420
    /// table 11b), when the programme has ISF objects; absent from the
    /// report otherwise, which so stays as it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isf: Option<IsfSummary>,
    pub dynamic_objects: usize,
    pub objects: usize,
    pub bed_chan_distribute: bool,
}

impl ProgramSummary {
    /// Whether the two have the same elements, which is what the outputs
    /// take a programme by (`oadec_spatial::Program`): the bed distribution
    /// flag and the way the programme is coded are not among them.
    fn same_elements(&self, other: &Self) -> bool {
        self.beds == other.beds
            && self.isf_index == other.isf_index
            && self.dynamic_objects == other.dynamic_objects
    }
}

/// The ISF objects of a programme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IsfSummary {
    /// `SR7.3.0.0` and so on.
    pub name: String,
    /// `M1` … in MULZ order.
    pub objects: Vec<String>,
}

impl IsfSummary {
    /// The ISF objects of `intermediate_spatial_format_idx` `index`, or
    /// `None` for a reserved one.
    #[must_use]
    pub fn of(index: u8) -> Option<Self> {
        let rings = ISF_RINGS[usize::from(index & 7)]?;
        Some(Self {
            name: format!("SR{}.{}.{}.{}", rings[0], rings[1], rings[2], rings[3]),
            objects: isf_object_names(index)?,
        })
    }
}

/// One trim configuration as a key for the tally; `None` when it is at its
/// default and has nothing to say.
fn trim_config_text(index: usize, c: &TrimConfig) -> Option<String> {
    if c.default_trim {
        return None;
    }
    if c.disable_trim {
        return Some(format!("{index}: disabled"));
    }
    let mut text = format!("{index}:");
    // A surround or height code that tables 36 and 37 reserve gives no
    // value; it is shown as the code it is.
    for (name, value, reserved) in [
        ("centre", c.centre_db, None),
        ("surround", c.surround_db, c.surround_reserved),
        ("height", c.height_db, c.height_reserved),
    ] {
        if let Some(db) = value {
            text.push_str(&format!(" {name} {db}"));
        } else if let Some(code) = reserved {
            text.push_str(&format!(" {name} reserved {code}"));
        }
    }
    for (name, value) in [
        ("top-bottom", c.balance_top_bottom),
        ("listener", c.balance_listener),
    ] {
        if let Some(b) = value {
            let amount = f32::from(b.sign) * b.amount;
            text.push_str(&format!(" {name} {amount:+}"));
        }
    }
    Some(text)
}

/// The label of object `index` in a dump, with its space: "bed " for an
/// object of a bed, "isf " for one of the intermediate spatial format, and
/// nothing for a dynamic object. `b_object_in_bed_or_ISF` says the first two
/// apart from the third and the programme the two apart: beds come first,
/// then the ISF objects (clause 5.6.4.8).
pub(crate) fn object_class(
    program: &ProgramAssignment,
    index: usize,
    in_bed_or_isf: bool,
) -> &'static str {
    if !in_bed_or_isf {
        ""
    } else if index < program.bed_objects() {
        "bed "
    } else {
        "isf "
    }
}

fn status_name(s: Status) -> &'static str {
    match s {
        Status::Default => "default",
        Status::Full => "full",
        Status::Reuse => "reuse",
        Status::Mixed => "mixed",
    }
}

/// Records where a rare value occurred, up to a cap. The counts answer "does
/// anything carry this", these answer "where do I cut a clip that does".
fn note_unit(seen: &mut Vec<u64>, unit: u64) {
    if seen.len() < 64 && seen.last() != Some(&unit) {
        seen.push(unit);
    }
}

fn gain_text(g: Gain) -> String {
    match g {
        Gain::Db(db) => format!("{db} dB"),
        Gain::MinusInfinity => "mute".to_string(),
    }
}

impl OamdSummary {
    fn new(unit_word: &'static str) -> Self {
        Self {
            unit_word,
            ..Self::default()
        }
    }

    /// Records the first problem, in the words of the check that found it.
    fn note(&mut self, message: impl FnOnce() -> String) {
        if self.first_error.is_none() {
            self.first_error = Some(message());
        }
    }

    fn take(&mut self, unit_index: u64, container_offset: Option<u32>, oamd: &Oamd) {
        self.payloads += 1;
        *self
            .container_sample_offsets
            .entry(container_offset.unwrap_or(0))
            .or_default() += 1;
        *self.object_counts.entry(oamd.object_count).or_default() += 1;
        if !oamd.padding_zero {
            self.padding_nonzero += 1;
        }
        let program = ProgramSummary {
            dyn_object_only: oamd.program.dyn_object_only,
            beds: oamd
                .program
                .beds
                .iter()
                .map(|b| b.channels.iter().map(|c| format!("{c:?}")).collect())
                .collect(),
            isf_index: oamd.program.isf_index,
            isf: oamd.program.isf_index.and_then(IsfSummary::of),
            dynamic_objects: oamd.program.dynamic_objects,
            objects: oamd.program.objects(),
            bed_chan_distribute: oamd.program.bed_chan_distribute,
        };
        if oamd.alternate_object_data_present {
            self.alternate_object_data += 1;
        }
        // the programme is that of the first payload that can be used
        let taken = self.check.take(oamd).is_ok();
        match &self.program {
            None if taken => self.program = Some(program),
            Some(p) if !p.same_elements(&program) => self.program_changes += 1,
            _ => {}
        }
        let counts = oamd.gain_and_size_counts();
        if !counts.gains_db.is_empty() {
            note_unit(&mut self.first_gain_units, unit_index);
        }
        if counts.sized > 0 {
            note_unit(&mut self.first_size_units, unit_index);
        }
        for (db, n) in &counts.gains_db {
            *self.object_gains_db.entry(db.to_string()).or_default() += n;
        }
        self.muted_updates += counts.muted;
        self.sized_updates += counts.sized;
        let mut unknown = false;
        for e in &oamd.elements {
            *self.element_ids.entry(e.id).or_default() += 1;
            if !e.padding_zero {
                self.padding_nonzero += 1;
            }
            if !e.size_ok {
                self.size_mismatches += 1;
                if self.first_error.is_none() {
                    self.first_error = Some(format!(
                        "{} {unit_index}: element {} declares {} bytes, which is not its size",
                        self.unit_word, e.id, e.size_bytes
                    ));
                }
            }
            if e.padding_bits >= 8 {
                self.padding_long += 1;
                if self.first_error.is_none() {
                    self.first_error = Some(format!(
                        "{} {unit_index}: element {} padded by {} bits",
                        self.unit_word, e.id, e.padding_bits
                    ));
                }
            }
            match &e.element {
                Element::Object(o) => {
                    *self
                        .blocks_per_payload
                        .entry(o.timing.blocks.len())
                        .or_default() += 1;
                    *self
                        .sample_offsets
                        .entry(o.timing.sample_offset)
                        .or_default() += 1;
                    for b in &o.timing.blocks {
                        *self
                            .block_offset_factors
                            .entry(b.block_offset_factor)
                            .or_default() += 1;
                        *self.ramp_durations.entry(b.ramp_duration).or_default() += 1;
                    }
                    for updates in &o.objects {
                        for u in updates {
                            *self
                                .basic_status
                                .entry(status_name(u.basic_status).to_string())
                                .or_default() += 1;
                            *self
                                .render_status
                                .entry(status_name(u.render_status).to_string())
                                .or_default() += 1;
                            if u.not_active {
                                self.inactive_updates += 1;
                            }
                            if !u.additional_table_data.is_empty() {
                                self.additional_table_data += 1;
                            }

                            if u.render_status != Status::Default {
                                if u.render.differential {
                                    self.differential_positions += 1;
                                }
                                let d = match u.render.distance {
                                    Distance::Unspecified => "unspecified".to_string(),
                                    Distance::Infinity => "infinity".to_string(),
                                    Distance::Factor(f) => format!("{f}"),
                                };
                                *self.distances.entry(d).or_default() += 1;
                                if u.render.screen_ref.is_some() {
                                    self.screen_referenced += 1;
                                }
                                if u.render.snap {
                                    self.snapped += 1;
                                }
                                *self
                                    .zone_constraints
                                    .entry(u.render.zone_constraints)
                                    .or_default() += 1;
                            }
                        }
                    }
                }
                Element::Trim(t) => {
                    self.payloads_with_trim += 1;
                    *self.warp_modes.entry(t.warp_mode).or_default() += 1;
                    *self
                        .global_trim_modes
                        .entry(t.global_trim_mode)
                        .or_default() += 1;
                    for (i, c) in t.configs.iter().enumerate() {
                        if let Some(text) = trim_config_text(i, c) {
                            *self.trim_configs.entry(text).or_default() += 1;
                        }
                    }
                    if t.disable_per_object.is_some() {
                        self.per_object_trim_disables += 1;
                    }
                }
                Element::ExtendedObject(_) => self.payloads_with_extended += 1,
                Element::Unknown(_) => unknown = true,
            }
        }
        if unknown {
            self.payloads_with_unknown_elements += 1;
        }
    }
}

fn dump_payload(
    unit_word: &str,
    unit_index: u64,
    container_offset: Option<u32>,
    oamd: &Oamd,
    out: &mut dyn Write,
) -> io::Result<()> {
    writeln!(
        out,
        "{unit_word} {unit_index}: OAMD v{} {} objects, container sample offset {:?}, {} elements, padding {} bits",
        oamd.version,
        oamd.object_count,
        container_offset,
        oamd.elements.len(),
        oamd.padding_bits
    )?;
    let p = &oamd.program;
    writeln!(
        out,
        "  program: dyn_only {} beds {:?} isf {:?} dynamic {}",
        p.dyn_object_only,
        p.beds.iter().map(|b| &b.channels).collect::<Vec<_>>(),
        p.isf_index,
        p.dynamic_objects
    )?;
    let ext = oamd.extended_object_element();
    for e in &oamd.elements {
        match &e.element {
            Element::Object(o) => {
                writeln!(
                    out,
                    "  object element ({} bytes, padding {}): sample_offset {} blocks {:?}",
                    e.size_bytes,
                    e.padding_bits,
                    o.timing.sample_offset,
                    o.timing
                        .blocks
                        .iter()
                        .map(|b| (b.block_offset_factor, b.ramp_duration))
                        .collect::<Vec<_>>()
                )?;
                for (i, updates) in o.objects.iter().enumerate() {
                    for (blk, u) in updates.iter().enumerate() {
                        let steps = ext
                            .and_then(|x| x.ext_precision.as_ref())
                            .and_then(|v| v.get(i))
                            .and_then(|v| v.get(blk))
                            .copied()
                            .unwrap_or([0; 3]);
                        let div = ext
                            .and_then(|x| x.divergence.as_ref())
                            .and_then(|v| v.get(i))
                            .and_then(|v| v.get(blk))
                            .copied();
                        let pos = u.render.position(steps);
                        writeln!(
                            out,
                            "    obj {i:2} blk {blk}: {}{} gain {} prio {:.3} [{}/{}] pos ({:.4}, {:.4}, {:.4}){} size ({:.3}, {:.3}, {:.3}) zone {}{} {}{}{}",
                            if u.not_active { "inactive " } else { "" },
                            object_class(&oamd.program, i, u.in_bed_or_isf),
                            gain_text(u.basic.gain),
                            u.basic.priority,
                            status_name(u.basic_status),
                            status_name(u.render_status),
                            pos[0],
                            pos[1],
                            pos[2],
                            if u.render.differential { " diff" } else { "" },
                            u.render.size[0],
                            u.render.size[1],
                            u.render.size[2],
                            u.render.zone_constraints,
                            if u.render.enable_elevation {
                                ""
                            } else {
                                " no-elev"
                            },
                            if u.render.snap { "snap " } else { "" },
                            match u.render.distance {
                                Distance::Unspecified => String::new(),
                                Distance::Infinity => "dist inf ".to_string(),
                                Distance::Factor(f) => format!("dist {f} "),
                            },
                            div.map_or(String::new(), |d| format!("div {d}"))
                        )?;
                    }
                }
            }
            Element::Trim(t) => writeln!(
                out,
                "  trim element: warp {} global mode {} configs {} per-object {:?}",
                t.warp_mode,
                t.global_trim_mode,
                t.configs.len(),
                t.disable_per_object
            )?,
            Element::ExtendedObject(x) => writeln!(
                out,
                "  extended object element: divergence {} ext precision {}",
                x.divergence.is_some(),
                x.ext_precision.is_some()
            )?,
            Element::Unknown(raw) => {
                writeln!(out, "  unknown element id {} ({} bytes)", e.id, raw.len())?;
            }
        }
    }

    Ok(())
}

/// Reads every Object Audio Metadata payload of one container into the
/// summary, and into the dump while it has room; returns whether the container
/// carried one.
fn take_container(
    summary: &mut OamdSummary,
    index: u64,
    c: &Container,
    opts: &Options,
    dumped: &mut usize,
    out: &mut dyn Write,
) -> io::Result<bool> {
    let mut any = false;
    for p in c.payloads.iter().filter(|p| p.id == PAYLOAD_ID_OAMD) {
        any = true;
        match Oamd::parse(&p.data) {
            Ok(oamd) => {
                summary.take(index, p.config.sample_offset, &oamd);
                if opts.dump.is_some_and(|n| *dumped < n) {
                    dump_payload(summary.unit_word, index, p.config.sample_offset, &oamd, out)?;
                    *dumped += 1;
                }
            }
            Err(e) => {
                if opts.dump.is_some() {
                    writeln!(
                        out,
                        "{} {index}: payload of {} bytes failed: {e}",
                        summary.unit_word,
                        p.data.len()
                    )?;
                    writeln!(
                        out,
                        "  {}",
                        p.data
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    )?;
                }
                summary.payloads += 1;
                summary.parse_errors += 1;
                if summary.first_error.is_none() {
                    summary.first_error = Some(format!("{} {index}: {e}", summary.unit_word));
                }
            }
        }
    }
    Ok(any)
}

/// TrueHD: the payloads ride in the Evolution frames of the access units.
///
/// A unit whose metadata cannot be read is counted, not skipped: a report that
/// leaves it out without a word reads like a stream that carries less.
fn walk_truehd(
    drive: impl FnOnce(emdf::UnitFn<'_>) -> Result<input::PassSummary>,
    opts: &Options,
    dumped: &mut usize,
    out: &mut dyn Write,
) -> Result<OamdSummary> {
    let mut summary = OamdSummary::new("access unit");
    let mut config: Option<StreamConfig> = None;
    let pass = drive(&mut |unit| {
        let index = summary.units;
        summary.units += 1;
        let (au, cfg) = match AccessUnit::parse(&unit.bytes, config.as_ref()) {
            Ok(x) => x,
            Err(e) => {
                summary.unparsed_units += 1;
                summary.note(|| format!("access unit {index}: {e}"));
                return Ok(());
            }
        };
        config = Some(cfg);
        if summary.program.is_none()
            && let Some(ms) = &au.major_sync
            && let Ok(declared) = crate::damf::program_from_major_sync(ms)
        {
            summary.check.set_columns(declared.elements());
        }
        let Some(extra) = &au.extra else {
            return Ok(());
        };
        // the checks `verify` makes of the block that carries the metadata
        if !extra.header_parity_ok {
            summary.extra_data_faults += 1;
            summary.note(|| format!("access unit {index}: extra data header parity mismatch"));
        }
        if !extra.padding_zero {
            summary.extra_data_faults += 1;
            summary.note(|| format!("access unit {index}: non-zero extra data padding"));
        }
        let frame = match &extra.kind {
            ExtraKind::Evolution { frame, .. } => frame,
            ExtraKind::Truncated => {
                summary.extra_data_faults += 1;
                summary
                    .note(|| format!("access unit {index}: extra data runs past the access unit"));
                return Ok(());
            }
            ExtraKind::Padding | ExtraKind::Opaque(_) => return Ok(()),
        };
        if extra.parity_ok == Some(false) {
            summary.extra_data_faults += 1;
            summary.note(|| format!("access unit {index}: Evolution parity mismatch"));
        }
        if frame.is_empty() {
            return Ok(());
        }
        let c = match container::parse_evolution(frame) {
            Ok(c) => c,
            Err(e) => {
                summary.container_errors += 1;
                summary.note(|| format!("access unit {index}: evolution frame: {e}"));
                return Ok(());
            }
        };
        if take_container(&mut summary, index, &c, opts, dumped, out)? {
            summary.units_with_oamd += 1;
        }
        Ok(())
    })?;
    summary.sync_errors = pass.stats.resyncs;
    summary.skipped_bytes = pass.stats.skipped_bytes;
    summary.trailing_bytes = pass.trailing_bytes;
    if pass.stats.resyncs > 0 {
        summary.note(|| {
            format!(
                "{} sync errors while framing the stream",
                pass.stats.resyncs
            )
        });
    }
    if pass.stats.skipped_bytes > 0 {
        summary.note(|| {
            format!(
                "{} bytes skipped while framing the stream",
                pass.stats.skipped_bytes
            )
        });
    }
    if pass.trailing_bytes > 0 {
        summary.note(|| {
            format!(
                "{} trailing bytes that formed no access unit",
                pass.trailing_bytes
            )
        });
    }
    Ok(summary)
}

/// AC-3 and E-AC-3: the payloads ride in the EMDF containers of the skip
/// fields, and every syncframe of the walk is a unit. The walk is the one
/// `emdf` makes, and what it could not read is judged as `emdf` judges it.
fn walk_eac3(
    containers: impl FnOnce(emdf::ContainerFn<'_>) -> Result<emdf::Walk>,
    opts: &Options,
    dumped: &mut usize,
    out: &mut dyn Write,
) -> Result<OamdSummary> {
    let mut summary = OamdSummary::new("frame");
    // a frame can hold more than one container and is counted once
    let mut last_with_oamd: Option<u64> = None;
    // what a listing in full could not be written for: the walk goes on and
    // the call ends with it
    let mut wrote: io::Result<()> = Ok(());
    let walk = containers(&mut |site, c| {
        // a container that does not open is counted once per frame by the walk,
        // in the words `emdf` uses, and only in a stream that carries EMDF
        let Ok(c) = c else {
            return;
        };
        let any = match take_container(&mut summary, site.frame_index, &c, opts, dumped, out) {
            Ok(any) => any,
            Err(e) => {
                emdf::keep(&mut wrote, Err(e));
                return;
            }
        };
        if any && last_with_oamd != Some(site.frame_index) {
            last_with_oamd = Some(site.frame_index);
            summary.units_with_oamd += 1;
        }
    })?;
    wrote?;
    summary.units = walk.frames;
    summary.sync_errors = walk.sync_errors;
    summary.skipped_bytes = walk.skipped_bytes;
    summary.crc_failures = walk.crc_failures;
    summary.unparsed_units = walk.unparsed_frames;
    summary.container_errors = walk.missing_containers;
    if let Some(first) = walk.first_missing.clone() {
        summary.note(|| first);
    }
    if walk.sync_errors > 0 {
        summary.note(|| format!("{} sync errors while framing the stream", walk.sync_errors));
    }
    if walk.unparsed_frames > 0 {
        summary.note(|| {
            format!(
                "{} frames did not parse as far as their skip fields",
                walk.unparsed_frames
            )
        });
    }
    if walk.crc_failures > 0 {
        summary.note(|| format!("{} syncframes whose CRC failed", walk.crc_failures));
    }
    if walk.skipped_bytes > 0 {
        summary.note(|| {
            format!(
                "{} bytes skipped while framing the stream",
                walk.skipped_bytes
            )
        });
    }
    Ok(summary)
}

/// What `oamd` found: the summary of its walk, the verdict of `verify` on the
/// same stream, and its own.
#[derive(Debug)]
pub struct Report {
    summary: OamdSummary,
    stream: crate::verify::StreamCheck,
    elapsed: f64,
    clean: bool,
}

/// Runs the command; returns `true` when every unit was read and every payload
/// parsed cleanly.
pub fn run(source: &Source, opts: &Options, out: &mut dyn Write) -> Result<bool> {
    let report = report(source, opts, out)?;
    report.print(opts.json, out)?;
    Ok(report.clean())
}

/// Walks the stream and judges it. Nothing is printed, but for what `--dump`
/// asks to see while the walk goes.
pub fn report(source: &Source, opts: &Options, out: &mut dyn Write) -> Result<Report> {
    let eac3 = crate::eac3::is_eac3(source).unwrap_or(false);
    let started = Instant::now();
    // the checks of `verify` read the stream in a pass of their own; run it
    // beside the walk instead of after it
    let check = crate::verify::spawn_stream_check(source);
    let mut dumped = 0usize;
    let summary = if eac3 {
        walk_eac3(
            |on_container| emdf::for_each_container(source, on_container),
            opts,
            &mut dumped,
            out,
        )
    } else {
        walk_truehd(
            |walk| input::for_each_unit(source, |unit| walk(&unit)),
            opts,
            &mut dumped,
            out,
        )
    };
    concluded(source.name(), summary?, started, || {
        crate::verify::join_stream_check(check)
    })
}

/// [`run`] of a stream read once from `reader`, which reports call `name`.
///
/// # Errors
/// As [`report_from`], and what writing the report gives.
pub fn run_from(
    name: &str,
    reader: impl std::io::Read,
    watcher: Option<std::sync::Arc<dyn crate::source::Watcher>>,
    opts: &Options,
    out: &mut dyn Write,
) -> Result<bool> {
    let report = report_from(name, reader, watcher, opts, out)?;
    report.print(opts.json, out)?;
    Ok(report.clean())
}

/// [`report`] of a stream read once from `reader`, which reports call
/// `name`: the walk and the checks of `verify` are lent the same units.
///
/// # Errors
/// As [`report`], and what reading gives.
pub fn report_from(
    name: &str,
    reader: impl std::io::Read,
    watcher: Option<std::sync::Arc<dyn crate::source::Watcher>>,
    opts: &Options,
    out: &mut dyn Write,
) -> Result<Report> {
    use crate::pipeline::{OnFrame, OnUnit, Pass, ac3_totals};
    let input = crate::api::head_of(name, reader)?;
    let codec = input.codec();
    let watcher = watcher.as_ref();
    let started = Instant::now();
    let check = std::cell::RefCell::new(Some(crate::verify::Checking::new(name, codec)));
    let mut dumped = 0usize;
    let summary = match codec {
        crate::pipeline::Codec::Ac3 => walk_eac3(
            |on_container| {
                let mut bytes = 0;
                let mut walk = emdf::containers_by(
                    |frame| {
                        let mut on = OnFrame(frame);
                        let end = Pass::run(
                            input,
                            name,
                            watcher,
                            &mut [&mut on, emdf::checking(&mut check.borrow_mut())?],
                        )?;
                        bytes = end.bytes;
                        Ok(ac3_totals(&end))
                    },
                    on_container,
                )?;
                walk.bytes = bytes;
                Ok(walk)
            },
            opts,
            &mut dumped,
            out,
        ),
        crate::pipeline::Codec::TrueHd => walk_truehd(
            |walk| {
                let mut on = OnUnit(walk);
                let end = Pass::run(
                    input,
                    name,
                    watcher,
                    &mut [&mut on, emdf::checking(&mut check.borrow_mut())?],
                )?;
                Ok(crate::pipeline::truehd_summary(&end))
            },
            opts,
            &mut dumped,
            out,
        ),
    };
    concluded(name, summary?, started, || {
        check.borrow_mut().take().map_or_else(
            || Err(anyhow::anyhow!("the checks were not made")),
            |c| c.verdict(),
        )
    })
}

/// The report of a walk over the stream reports call `name`; `verdict` is
/// what `verify`'s checks came to.
fn concluded(
    name: &str,
    mut summary: OamdSummary,
    started: Instant,
    verdict: impl FnOnce() -> Result<crate::verify::StreamCheck>,
) -> Result<Report> {
    if summary.units == 0 {
        return Err(crate::info::no_stream_named(name));
    }
    // what the walk does not read, the audio of either codec and on E-AC-3 the
    // JOC payloads, the payload configuration and the complexity index,
    // `verify` checks: take its verdict rather than re-derive a part of it
    let stream = verdict()?;
    if !stream.clean
        && let Some(problem) = &stream.first_problem
    {
        summary.note(|| problem.clone());
    }
    let elapsed = started.elapsed().as_secs_f64();
    let clean = stream.clean
        && summary.parse_errors == 0
        && summary.padding_long == 0
        && summary.padding_nonzero == 0
        && summary.sync_errors == 0
        && summary.unparsed_units == 0
        && summary.container_errors == 0
        && summary.extra_data_faults == 0
        && summary.skipped_bytes == 0
        && summary.trailing_bytes == 0
        && summary.crc_failures == 0;
    Ok(Report {
        summary,
        stream,
        elapsed,
        clean,
    })
}

impl Report {
    /// Whether every unit was read, every payload parsed cleanly and `verify`
    /// calls the stream clean.
    #[must_use]
    pub fn clean(&self) -> bool {
        self.clean
    }

    /// The report as `oamd --json` prints it.
    ///
    /// # Errors
    /// When a part of the report does not serialise, which none does.
    pub fn json(&self) -> Result<serde_json::Value> {
        let mut value = serde_json::to_value(&self.summary)?;
        value["verify"] = serde_json::to_value(&self.stream)?;
        value["clean"] = serde_json::json!(self.clean);
        value["seconds"] = serde_json::json!(self.elapsed);
        Ok(value)
    }

    /// Prints the report on stdout, as JSON or as text.
    ///
    /// # Errors
    /// As [`Report::json`].
    pub fn print(&self, json: bool, out: &mut dyn Write) -> Result<()> {
        if json {
            writeln!(out, "{}", serde_json::to_string_pretty(&self.json()?)?)?;
            return Ok(());
        }
        let (summary, stream) = (&self.summary, &self.stream);
        let (elapsed, clean) = (self.elapsed, self.clean);
        writeln!(
            out,
            "OAMD payloads:     {} in {} of {} {}s; {} parse errors, {} non-zero paddings, {} long paddings, {} size mismatches",
            summary.payloads,
            summary.units_with_oamd,
            summary.units,
            summary.unit_word,
            summary.parse_errors,
            summary.padding_nonzero,
            summary.padding_long,
            summary.size_mismatches
        )?;
        writeln!(
            out,
            "Unread:            {} sync errors, {} bytes skipped, {} trailing bytes, {} CRC failures, {} unparsed {}s, {} containers that did not open, {} extra-data faults",
            summary.sync_errors,
            summary.skipped_bytes,
            summary.trailing_bytes,
            summary.crc_failures,
            summary.unparsed_units,
            summary.unit_word,
            summary.container_errors,
            summary.extra_data_faults
        )?;
        writeln!(
            out,
            "Verify:            {}",
            if stream.clean {
                "clean"
            } else {
                "non-conformant"
            }
        )?;
        if let Some(p) = &summary.program {
            writeln!(
                out,
                "Program:           dyn_only {} beds {:?} isf {:?} dynamic objects {} ({} objects), {} changes",
                p.dyn_object_only,
                p.beds,
                p.isf_index,
                p.dynamic_objects,
                p.objects,
                summary.program_changes
            )?;
            if let Some(isf) = &p.isf {
                writeln!(
                    out,
                    "ISF objects:       {} ({}): {}",
                    isf.name,
                    isf.objects.len(),
                    isf.objects.join(" ")
                )?;
            }
        }
        writeln!(out, "Object counts:     {:?}", summary.object_counts)?;
        writeln!(out, "Element ids:       {:?}", summary.element_ids)?;
        writeln!(out, "Blocks/payload:    {:?}", summary.blocks_per_payload)?;
        writeln!(
            out,
            "Container offsets: {:?}",
            summary.container_sample_offsets
        )?;
        writeln!(out, "Sample offsets:    {:?}", summary.sample_offsets)?;
        writeln!(out, "Block offsets:     {:?}", summary.block_offset_factors)?;
        writeln!(out, "Ramp durations:    {:?}", summary.ramp_durations)?;
        writeln!(
            out,
            "Statuses:          basic {:?} render {:?}",
            summary.basic_status, summary.render_status
        )?;
        writeln!(
            out,
            "Updates:           {} inactive, {} differential positions, {} screen-referenced, {} snapped, {} with table data",
            summary.inactive_updates,
            summary.differential_positions,
            summary.screen_referenced,
            summary.snapped,
            summary.additional_table_data
        )?;
        writeln!(
            out,
            "Gain and size:     {} non-unity gains {:?}, {} mutes, {} non-zero sizes{}",
            summary.object_gains_db.values().sum::<u64>(),
            summary.object_gains_db,
            summary.muted_updates,
            summary.sized_updates,
            if summary.first_gain_units.is_empty() && summary.first_size_units.is_empty() {
                String::new()
            } else {
                format!(
                    " (first {}s: gain {:?}, size {:?})",
                    summary.unit_word, summary.first_gain_units, summary.first_size_units
                )
            }
        )?;
        writeln!(out, "Distances:         {:?}", summary.distances)?;
        writeln!(out, "Zone constraints:  {:?}", summary.zone_constraints)?;
        writeln!(
            out,
            "Elements:          {} payloads with trim, {} with extended object data, {} with unknown ids",
            summary.payloads_with_trim,
            summary.payloads_with_extended,
            summary.payloads_with_unknown_elements
        )?;
        if summary.payloads_with_trim > 0 {
            writeln!(
                out,
                "Trim:              warp modes {:?}, global modes {:?}, configurations {:?}, per-object disables {}",
                summary.warp_modes,
                summary.global_trim_modes,
                summary.trim_configs,
                summary.per_object_trim_disables
            )?;
        }
        if let Some(e) = &summary.first_error {
            writeln!(out, "First problem:     {e}")?;
        }
        writeln!(out, "Speed:             {elapsed:.2} s")?;
        writeln!(
            out,
            "Result:            {}",
            if clean { "CLEAN" } else { "PROBLEMS" }
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oadec_emdf::oamd::{
        Balance, ELEMENT_OBJECT, ELEMENT_TRIM, ElementMd, ObjectElement, ProgramAssignment,
        TrimConfig, TrimElement, UpdateTiming,
    };

    /// The ISF type of a programme is named with its objects, all six of
    /// table 11b, and a programme without one writes the report it wrote
    /// before: no `isf` field.
    #[test]
    fn the_isf_objects_of_a_programme_are_named() {
        let all: Vec<(String, usize)> = (0..6)
            .map(|i| {
                let s = IsfSummary::of(i).unwrap();
                (s.name, s.objects.len())
            })
            .collect();
        assert_eq!(
            all,
            [
                ("SR3.1.0.0".to_string(), 4),
                ("SR5.3.0.0".to_string(), 8),
                ("SR7.3.0.0".to_string(), 10),
                ("SR9.5.0.0".to_string(), 14),
                ("SR7.5.3.0".to_string(), 15),
                ("SR15.9.5.1".to_string(), 30),
            ]
        );
        assert_eq!(IsfSummary::of(6), None);
        assert_eq!(IsfSummary::of(7), None);
        let thirty = IsfSummary::of(5).unwrap();
        assert_eq!(thirty.objects.first().map(String::as_str), Some("M1"));
        assert_eq!(thirty.objects.last().map(String::as_str), Some("Z1"));
        let none = ProgramSummary {
            dyn_object_only: true,
            beds: Vec::new(),
            isf_index: None,
            isf: None,
            dynamic_objects: 3,
            objects: 4,
            bed_chan_distribute: false,
        };
        let json = serde_json::to_value(&none).unwrap();
        assert!(json.get("isf").is_none(), "{json}");
        assert!(json.get("isf_index").is_some());
    }

    /// A programme is its beds, its ISF objects and its dynamic objects, as the
    /// outputs hold it: the bed distribution flag and the way an LFE before
    /// dynamic objects is said (`b_dyn_object_only_program`) change no element
    /// of it, and are no change of programme.
    #[test]
    fn r19_a_flag_of_the_programme_is_no_change_of_programme() {
        use oadec_emdf::oamd::{Bed, BedChannel};
        let lfe = Bed {
            lfe_only: true,
            standard: true,
            channels: vec![BedChannel::LFE],
        };
        let plain = TrimElement {
            warp_mode: 0,
            reserved: 0,
            global_trim_mode: 0,
            configs: Vec::new(),
            disable_per_object: None,
        };
        let with = |program: ProgramAssignment| Oamd {
            program,
            ..payload(plain.clone(), false, false)
        };
        let base = ProgramAssignment {
            dyn_object_only: true,
            beds: vec![lfe.clone()],
            dynamic_objects: 3,
            ..ProgramAssignment::default()
        };
        let changes = |next: ProgramAssignment| {
            let mut s = OamdSummary::new("access unit");
            s.take(0, None, &with(base.clone()));
            s.take(1, None, &with(next));
            s.program_changes
        };
        assert_eq!(changes(base.clone()), 0);
        let flags = ProgramAssignment {
            dyn_object_only: false,
            bed_chan_distribute: true,
            content_description: 0b0101,
            ..base.clone()
        };
        assert_eq!(changes(flags), 0);
        let mut another = base.clone();
        another.dynamic_objects = 4;
        assert_eq!(changes(another), 1);
        let mut another = base.clone();
        another.beds.clear();
        assert_eq!(changes(another), 1);
        let mut another = base.clone();
        another.isf_index = Some(0);
        assert_eq!(changes(another), 1);
    }

    fn payload(trim: TrimElement, alternate: bool, distribute: bool) -> Oamd {
        let element = |id, element| ElementMd {
            id,
            size_bytes: 1,
            alternate_id: None,
            discard_unknown: false,
            element,
            size_ok: true,
            padding_bits: 0,
            padding_zero: true,
        };
        // without it no output can use the payload
        let objects = Element::Object(ObjectElement {
            timing: UpdateTiming {
                sample_offset: 0,
                blocks: Vec::new(),
            },
            reserved: None,
            objects: Vec::new(),
        });
        Oamd {
            version: 0,
            object_count: 2,
            program: ProgramAssignment {
                bed_chan_distribute: distribute,
                ..ProgramAssignment::default()
            },
            alternate_object_data_present: alternate,
            elements: vec![
                element(ELEMENT_OBJECT, objects),
                element(ELEMENT_TRIM, Element::Trim(trim)),
            ],
            padding_bits: 0,
            padding_zero: true,
        }
    }

    #[test]
    fn a_trim_element_is_counted_by_what_it_says_and_not_only_by_being_there() {
        let mut configs = vec![
            TrimConfig {
                default_trim: true,
                ..TrimConfig::default()
            };
            9
        ];
        configs[3] = TrimConfig {
            centre_db: Some(-3.0),
            surround_db: Some(-6.0),
            height_db: Some(-9.0),
            balance_top_bottom: Some(Balance {
                sign: 1,
                amount: 0.5,
            }),
            balance_listener: Some(Balance {
                sign: -1,
                amount: 0.25,
            }),
            ..TrimConfig::default()
        };
        configs[5] = TrimConfig {
            disable_trim: true,
            ..TrimConfig::default()
        };
        let custom = TrimElement {
            warp_mode: 1,
            reserved: 0,
            global_trim_mode: 2,
            configs,
            disable_per_object: Some(vec![true, false]),
        };
        let plain = TrimElement {
            warp_mode: 1,
            reserved: 0,
            global_trim_mode: 0,
            configs: Vec::new(),
            disable_per_object: None,
        };

        let mut s = OamdSummary::default();
        s.take(0, None, &payload(custom, false, true));
        s.take(1, None, &payload(plain, true, true));

        assert_eq!(s.payloads_with_trim, 2);
        assert_eq!(s.warp_modes, BTreeMap::from([(1, 2)]));
        assert_eq!(s.global_trim_modes, BTreeMap::from([(0, 1), (2, 1)]));
        assert_eq!(
            s.trim_configs,
            BTreeMap::from([
                (
                    "3: centre -3 surround -6 height -9 top-bottom +0.5 listener -0.25".to_string(),
                    1
                ),
                ("5: disabled".to_string(), 1),
            ])
        );
        assert_eq!(s.per_object_trim_disables, 1);
        assert_eq!(s.alternate_object_data, 1);
        assert!(s.program.unwrap().bed_chan_distribute);
    }

    /// Tables 36 and 37 reserve `trim_surround` and `trim_height` 0 to 3:
    /// the parser gives them no value and keeps the code, and the tally
    /// names the code (round 7, option B). A centre value is a value.
    #[test]
    fn a_reserved_trim_code_is_tallied_as_the_code_it_is() {
        let mut configs = vec![
            TrimConfig {
                default_trim: true,
                ..TrimConfig::default()
            };
            9
        ];
        configs[0] = TrimConfig {
            centre_db: Some(6.0),
            surround_reserved: Some(2),
            height_reserved: Some(0),
            ..TrimConfig::default()
        };
        configs[1] = TrimConfig {
            surround_db: Some(-1.5),
            height_reserved: Some(3),
            ..TrimConfig::default()
        };
        let trim = TrimElement {
            warp_mode: 1,
            reserved: 0,
            global_trim_mode: 2,
            configs,
            disable_per_object: None,
        };
        let mut s = OamdSummary::default();
        s.take(0, None, &payload(trim, false, false));
        assert_eq!(
            s.trim_configs,
            BTreeMap::from([
                (
                    "0: centre 6 surround reserved 2 height reserved 0".to_string(),
                    1
                ),
                ("1: surround -1.5 height reserved 3".to_string(), 1),
            ])
        );
    }
}

/// Round 7, P3: Object Audio Metadata payloads written bit by bit from the
/// syntax of ETSI TS 103 420 V1.2.1 clause 5.5 (no `oadec-synth`), for the
/// rule tests of both families (`scan.rs` for TrueHD, `eac3.rs` for the AC-3
/// family).
///
/// Every payload is version 0 with one dynamic object and no bed: the
/// programme assignment is `b_dyn_object_only_program` 1, `b_lfe_present` 0.
/// The object element is the one of `oadec-spatial`'s known-answer vectors:
/// one block at sample offset 0, a ramp of 1536, the object active at 0 dB,
/// default priority, x 10, y 31, z 0, no distance, the zone given, elevation
/// on, size 0, no screen reference, no snap, no table data.
#[cfg(test)]
pub(crate) mod vectors {
    /// A bit string, most significant bit first.
    #[derive(Debug, Clone, Default)]
    pub struct Bits(pub Vec<bool>);

    impl Bits {
        pub fn push(&mut self, n: usize, value: u64) {
            assert!(value < (1 << n), "{value} in {n} bits");
            for i in (0..n).rev() {
                self.0.push((value >> i) & 1 == 1);
            }
        }

        fn of(n: usize, value: u64) -> Self {
            let mut b = Self::default();
            b.push(n, value);
            b
        }
    }

    /// One `oa_element_md()` (clause 5.5.4): its id, the alternate id written
    /// when the payload declares alternates, `b_discard_unknown_element`,
    /// the body, and what follows the body inside the declared size (then
    /// zeros to the byte).
    #[derive(Debug, Clone)]
    pub struct El {
        pub id: u64,
        pub alternate: u64,
        pub discard: bool,
        pub body: Bits,
        pub padding: Bits,
    }

    pub fn el(id: u64, body: Bits) -> El {
        El {
            id,
            alternate: 0,
            discard: false,
            body,
            padding: Bits::default(),
        }
    }

    /// `object_element()` (clause 5.5.5) for the one object, with
    /// `zone_constraints_idx` `zone`.
    pub fn object(zone: u64) -> Bits {
        let mut b = Bits::default();
        b.push(2, 0); // sample_offset_code
        b.push(3, 0); // num_obj_info_blocks_bits: one block
        b.push(6, 0); // block_offset_factor_bits
        b.push(2, 2); // ramp_duration_code: 1536
        b.push(1, 1); // b_reserved_data_not_present
        b.push(1, 0); // b_object_not_active
        b.push(2, 0); // object_gain_idx: 0 dB
        b.push(1, 1); // b_default_object_priority
        b.push(6, 10); // pos3D_X_bits
        b.push(6, 31); // pos3D_Y_bits
        b.push(1, 1); // pos3D_Z_sign_bits
        b.push(4, 0); // pos3D_Z_bits
        b.push(1, 0); // b_object_distance_specified
        b.push(3, zone); // zone_constraints_idx
        b.push(1, 1); // b_enable_elevation
        b.push(2, 0); // object_size_idx
        b.push(1, 0); // b_object_use_screen_ref
        b.push(1, 0); // b_object_snap
        b.push(1, 0); // b_additional_table_data_exists
        b
    }

    /// `trim_element()` (clause 5.5.12) for one object: `warp_mode` 1, the
    /// two `reserved` bits, `global_trim_mode`, and for mode 2 configuration
    /// 0 with `trim_balance_presence[]` and its one code, the other eight
    /// `b_default_trim`; then `b_disable_trim_per_obj` 0.
    /// `trim_balance_presence[3]` (surround) is bit 1 of the five.
    pub fn trim(reserved: u64, global_trim_mode: u64, presence: u64, code: u64) -> Bits {
        let mut b = Bits::default();
        b.push(2, 1); // warp_mode
        b.push(2, reserved);
        b.push(2, global_trim_mode);
        if global_trim_mode == 2 {
            b.push(1, 0); // b_default_trim
            b.push(1, 0); // b_disable_trim
            b.push(5, presence);
            b.push(4, code);
            for _ in 1..9 {
                b.push(1, 1); // b_default_trim
            }
        }
        b.push(1, 0); // b_disable_trim_per_obj
        b
    }

    /// `trim_element()` (clause 5.5.12) of `warp_mode` `warp`, the two
    /// `reserved` bits 0, `global_trim_mode` 0 (no configuration) and
    /// `b_disable_trim_per_obj` 0.
    pub fn warp(warp: u64) -> Bits {
        let mut b = Bits::default();
        b.push(2, warp); // warp_mode
        b.push(2, 0); // reserved
        b.push(2, 0); // global_trim_mode: default trims
        b.push(1, 0); // b_disable_trim_per_obj
        b
    }

    /// `extended_object_element()` (clause 5.5.13), and with a divergence
    /// of `object_div_mode` 2 and `object_div_code` `code` for the object.
    pub fn extended(divergence_code: Option<u64>) -> Bits {
        let mut b = Bits::default();
        match divergence_code {
            None => b.push(1, 0), // b_obj_div_block
            Some(code) => {
                b.push(1, 1); // b_obj_div_block
                b.push(1, 1); // b_object_divergence
                b.push(2, 2); // object_div_mode
                b.push(6, code); // object_div_code
            }
        }
        b.push(1, 0); // b_ext_prec_pos_block
        b
    }

    /// `object_audio_metadata_payload()` (clause 5.5.2) with the elements
    /// given, `trailing` after the last one, and zeros to the byte.
    pub fn payload(alternate: bool, elements: &[El], trailing: &Bits) -> Vec<u8> {
        let mut w = Bits::default();
        w.push(2, 0); // oa_md_version_bits
        w.push(5, 0); // object_count_bits: one object
        w.push(1, 1); // b_dyn_object_only_program
        w.push(1, 0); // b_lfe_present
        w.push(1, u64::from(alternate)); // b_alternate_object_data_present
        w.push(4, elements.len() as u64); // oa_element_count_bits
        for e in elements {
            let inner = usize::from(alternate) * 4 + 1 + e.body.0.len() + e.padding.0.len();
            let size = inner.div_ceil(8);
            w.push(4, e.id); // oa_element_id_idx
            w.push(4, size as u64 - 1); // oa_element_size_bits, one group
            w.push(1, 0); // b_read_more
            if alternate {
                w.push(4, e.alternate); // alternate_object_data_id_idx
            }
            w.push(1, u64::from(e.discard)); // b_discard_unknown_element
            w.0.extend_from_slice(&e.body.0);
            w.0.extend_from_slice(&e.padding.0);
            for _ in inner..size * 8 {
                w.0.push(false); // padding
            }
        }
        w.0.extend_from_slice(&trailing.0);
        w.0.chunks(8)
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0u8, |a, (i, &bit)| a | (u8::from(bit) << (7 - i)))
            })
            .collect()
    }

    fn only(elements: &[El]) -> Vec<u8> {
        payload(false, elements, &Bits::default())
    }

    /// The object element alone: nothing unread, nothing reserved.
    pub fn clean() -> Vec<u8> {
        only(&[el(1, object(0))])
    }

    /// An element of id 3 (table 26 reserves it): 15 bits after the discard
    /// flag make two bytes; `b_discard_unknown_element` 1.
    pub fn unknown_id_3() -> Vec<u8> {
        let mut three = el(3, Bits::of(15, 0x2A5A));
        three.discard = true;
        only(&[el(1, object(0)), three])
    }

    /// An element of a reserved `id` after the object element, one byte.
    pub fn unknown_id(id: u64) -> Vec<u8> {
        only(&[el(1, object(0)), el(id, Bits::of(7, 0))])
    }

    /// An extended object element before the object element.
    pub fn extended_before_object() -> Vec<u8> {
        only(&[el(5, extended(None)), el(1, object(0))])
    }

    /// Two object elements, and an extended object element after them.
    pub fn extended_after_second_object() -> Vec<u8> {
        only(&[el(1, object(0)), el(1, object(0)), el(5, extended(None))])
    }

    /// Two trim elements after the object element.
    pub fn second_trim() -> Vec<u8> {
        only(&[
            el(1, object(0)),
            el(2, trim(0, 0, 0, 0)),
            el(2, trim(0, 1, 0, 0)),
        ])
    }

    /// The object element with `alternate_object_data_id_idx` 1 (table 27
    /// reserves it).
    pub fn alternate_id_1() -> Vec<u8> {
        let mut object = el(1, object(0));
        object.alternate = 1;
        payload(true, &[object], &Bits::default())
    }

    /// The object element with a byte 0x01 of padding inside its size.
    pub fn element_padding() -> Vec<u8> {
        let mut object = el(1, object(0));
        object.padding = Bits::of(8, 0x01);
        only(&[object])
    }

    /// A byte 0x80 after the last element.
    pub fn trailing_padding() -> Vec<u8> {
        payload(false, &[el(1, object(0))], &Bits::of(8, 0x80))
    }

    /// A trim element whose two reserved bits are 0b01.
    pub fn trim_reserved_bits() -> Vec<u8> {
        only(&[el(1, object(0)), el(2, trim(0b01, 0, 0, 0))])
    }

    /// `trim_surround` code `code` in configuration 0 (table 36 reserves 0 to 3).
    pub fn trim_surround(code: u64) -> Vec<u8> {
        only(&[el(1, object(0)), el(2, trim(0, 2, 0b00010, code))])
    }

    /// `global_trim_mode` 3 (table 33 reserves it).
    pub fn global_trim_mode_3() -> Vec<u8> {
        only(&[el(1, object(0)), el(2, trim(0, 3, 0, 0))])
    }

    /// `object_div_code` `code` of `object_div_mode` 2 (table 42 reserves 0).
    pub fn divergence_code(code: u64) -> Vec<u8> {
        only(&[el(1, object(0)), el(5, extended(Some(code)))])
    }

    /// The object at `zone_constraints_idx` `zone` (table 20 reserves 6, 7).
    pub fn zone(zone: u64) -> Vec<u8> {
        only(&[el(1, object(zone))])
    }

    /// Every payload above parses, with the element types it is written for.
    #[test]
    fn every_vector_parses() {
        use oadec_emdf::oamd::{Element, Oamd};
        let mut all = vec![
            clean(),
            unknown_id_3(),
            extended_before_object(),
            extended_after_second_object(),
            second_trim(),
            alternate_id_1(),
            element_padding(),
            trailing_padding(),
            trim_reserved_bits(),
            trim_surround(2),
            global_trim_mode_3(),
            divergence_code(0),
            zone(6),
        ];
        all.extend([0, 4, 6, 15].map(unknown_id));
        for (k, bytes) in all.iter().enumerate() {
            let oamd = Oamd::parse(bytes).unwrap_or_else(|e| panic!("vector {k}: {e}"));
            assert!(
                oamd.elements
                    .iter()
                    .any(|e| matches!(e.element, Element::Object(_))),
                "vector {k}"
            );
        }
        // the clean payload, by hand: KA-1 payload 1 of oadec-spatial's
        // ledger_known_answers.rs
        assert_eq!(
            clean(),
            [0x01, 0x04, 0x54, 0x00, 0x14, 0x4a, 0x7e, 0x01, 0x00]
        );
    }
}

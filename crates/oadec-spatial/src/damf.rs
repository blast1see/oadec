//! Dolby Atmos Master Format writer: `<name>.atmos` (presentation description),
//! `<name>.atmos.metadata` (element events) and `<name>.atmos.audio` (CAF).
//!
//! There is no public specification of DAMF. The layout follows what the Dolby
//! encoder accepts: version 0.5.1 headers as the other public decoder writes
//! them (Apache-2.0, read for facts), with a full first event per element and
//! only the changed fields in later events.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use oadec_emdf::oamd::{Balance, BedChannel, Gain, TRIM_CONFIGS, TrimConfig};

use crate::caf::CafWriter;
use crate::loss::{LossKind, LossLedger};
use crate::program::{
    BedState, DAMF_BED_ORDER, ElementState, Event, FIRST_OBJECT_ID, IsfPolicy, ObjectState,
    Program, STANDARD_BED, WarpMode, bed_channel_id, damf_channel_name, written_trim, zones_name,
};

/// DAMF version written.
pub const DAMF_VERSION: &str = "0.5.1";

/// Frame rates a `.atmos` header may carry, as the Dolby tools list them. The
/// rate is header data for picture-locked workflows; event timing is in
/// samples and does not depend on it.
pub const DAMF_FRAME_RATES: [&str; 5] = ["23.976", "24", "25", "29.97", "30"];

/// Options of the writer.
#[derive(Debug, Clone)]
pub struct DamfOptions {
    /// Write the full ten-channel 7.1.2 bed (silence in unused slots) beside
    /// the other coded bed channels, all in the order Dolby's encoder takes
    /// ([`DAMF_BED_ORDER`]): a bed without Lfh and Rfh starts with the ten of
    /// 7.1.2, one with them has them before Lts and Rts.
    pub bed_conform: bool,
    /// Frame rate written to the `.atmos` file.
    pub fps: String,
    /// Tool name and version written to the `.atmos` file.
    pub creation_tool: String,
    pub creation_tool_version: String,
    /// What to do with intermediate-spatial-format elements, which DAMF
    /// cannot represent: refuse (the default) or drop and count.
    pub isf: IsfPolicy,
    /// The warp mode to write. `None` writes no `warpMode`, which Dolby's
    /// encoders read as warping.
    pub warp_mode: Option<WarpMode>,
    /// The trim configurations a trim element declares
    /// (`program::declared_trim`: those of `global_trim_mode` 2, the nine
    /// disabled of mode 1) to write as a nested `trimMode` block, by index
    /// (`3 * heights + surrounds`). What of them is written is
    /// [`written_trim`]; a set with nothing to write writes no block. Opt-in (`--trim-mode stream`):
    /// `None`, the default, writes no `trimMode` and the set is byte for
    /// byte what it was without the option.
    pub trim: Option<Vec<TrimConfig>>,
}

impl Default for DamfOptions {
    fn default() -> Self {
        Self {
            bed_conform: true,
            fps: "24".to_string(),
            creation_tool: "oadec".to_string(),
            creation_tool_version: env!("CARGO_PKG_VERSION").to_string(),
            isf: IsfPolicy::Error,
            warp_mode: None,
            trim: None,
        }
    }
}

/// How many surrounds and how many heights, in the names of the trim
/// configurations, by count index (0, 1, 2).
const TRIM_AMOUNTS: [&str; 3] = ["No", "Some", "Many"];

/// The DAMF name of the trim configuration at `index` of a trim element:
/// the index is `3 * heights + surrounds` (round 7, M8.3: nine masters, a
/// centre trim in one configuration each, came back at these indices).
fn trim_config_name(index: usize) -> String {
    format!(
        "{}Surrounds{}Heights",
        TRIM_AMOUNTS[index % 3],
        TRIM_AMOUNTS[index / 3]
    )
}

/// A balance as a master writes it: a fraction, positive towards the back
/// (round 8, M9.21 B: +0.5, -0.5, +0.25 and -0.75 came back as sign codes
/// 1, 0, 1, 0 and amounts 7, 7, 3, 11, `(amount + 1) / 16`).
fn balance_value(b: Balance) -> f32 {
    f32::from(b.sign) * b.amount
}

/// The `trimMode` block of the presentation for `configs`: under it, each
/// configuration [`written_trim`] keeps, by name, with its fields, the form
/// Dolby's encoders were measured to read: `centerTrim` and `surroundTrim`
/// (round 7, M8.3), `heightTrim` in dB and the two balances as fractions
/// (round 8, M9.21 B), and `autoTrim: false` alone for a disabled
/// configuration (M9.21 B). Empty when none is kept.
fn trim_mode_block(configs: &[TrimConfig]) -> String {
    let mut block = String::new();
    for (index, c) in written_trim(configs).iter().enumerate().take(TRIM_CONFIGS) {
        if c.default_trim {
            continue;
        }
        if block.is_empty() {
            block.push_str("    trimMode:");
            block.push('\n');
        }
        block.push_str(&format!("      {}:\n", trim_config_name(index)));
        if c.disable_trim {
            block.push_str("        autoTrim: false\n");
        }
        let fields = [
            ("centerTrim", c.centre_db),
            ("surroundTrim", c.surround_db),
            ("heightTrim", c.height_db),
            (
                "frontBackBalanceOverheadFloor",
                c.balance_top_bottom.map(balance_value),
            ),
            (
                "frontBackBalanceListener",
                c.balance_listener.map(balance_value),
            ),
        ];
        for (name, value) in fields {
            if let Some(v) = value {
                block.push_str(&format!("        {name}: {v}\n"));
            }
        }
    }
    block
}

/// Errors of the writer.
#[derive(Debug, thiserror::Error)]
pub enum DamfError {
    /// I/O.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The programme has intermediate-spatial-format objects, which DAMF
    /// cannot represent, and the options said not to drop them.
    #[error(
        "{count} intermediate-spatial-format objects ({isf_type}) cannot be represented in a Dolby Atmos master file"
    )]
    IsfNotRepresentable {
        /// ISF objects in the programme.
        count: usize,
        /// The ISF type (table 11b), or "reserved type".
        isf_type: String,
    },
    /// A frame rate the `.atmos` header cannot carry.
    #[error("frame rate {0} is not one of 23.976, 24, 25, 29.97 or 30")]
    InvalidFps(String),
    /// Two bed instances carry the same channel; the set has one channel and
    /// one element id for it, so one instance would overwrite the other.
    #[error(
        "bed channel {0:?} is carried by more than one bed instance, and a Dolby Atmos master file has one channel for it"
    )]
    RepeatedBedChannel(BedChannel),
    /// A file of the set could not be made, as [`DamfError::Io`] says it,
    /// and a file made before it could not be taken back: `lines` says
    /// each such file, as [`crate::remove_taken_back`] returns it, for the
    /// caller to say before the error. Written as `error` alone.
    #[error("{error}")]
    NotTakenBack {
        /// What making the file failed with.
        error: io::Error,
        /// A line for each file left, in the order they were made.
        lines: Vec<String>,
    },
}

/// The bed channels of a set and their ids, in the order they are written,
/// in the header and in the audio: conformed, the ten of the 7.1.2 bed and
/// every other channel coded, in [`DAMF_BED_ORDER`] (round 8, M9.23: Dolby's
/// encoder refuses Lts and Rts before Lfh and Rfh), which moves only Lfh and
/// Rfh of where they were; otherwise the coded channels as coded.
fn bed_layout(coded: &[BedChannel], conform: bool) -> Vec<(u32, BedChannel)> {
    let mut layout: Vec<BedChannel> = Vec::new();
    if conform {
        layout.extend(STANDARD_BED);
        layout.extend(coded.iter().filter(|ch| !STANDARD_BED.contains(ch)));
        layout.sort_by_key(|ch| DAMF_BED_ORDER.iter().position(|c| c == ch));
    } else {
        layout.extend_from_slice(coded);
    }
    layout
        .into_iter()
        .map(|ch| (bed_channel_id(ch), ch))
        .collect()
}

/// Where an element's audio goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// Audio channel index.
    Channel(usize),
    /// Not representable (ISF objects).
    None,
}

/// Summary returned when the set is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamfSummary {
    /// Frames written to the audio file.
    pub frames: u64,
    /// Events written to the metadata file.
    pub events: u64,
    /// Audio channels.
    pub channels: usize,
    /// What the set does not carry of the programme it was given.
    pub losses: LossLedger,
}

/// Streaming DAMF writer.
#[derive(Debug)]
pub struct DamfWriter {
    audio: Audio,
    metadata: BufWriter<File>,
    /// Audio channel of each element in stream order.
    slots: Vec<Slot>,
    channels: usize,
    events: u64,
    /// The `rampLength` last written per element, which a reader holds until
    /// the next one. An element is here from its first event on.
    ramps: BTreeMap<u32, u32>,
    frame: Vec<i32>,
    /// The channels of the rows of one call of `write_frames`.
    rows: Vec<i32>,
    paths: [PathBuf; 3],
    losses: LossLedger,
    /// Last sample position written per element: the metadata is streamed,
    /// so an earlier event cannot be moved, only declared.
    last_pos: BTreeMap<u32, u64>,
}

#[derive(Debug)]
enum Audio {
    Caf(CafWriter),
    Omitted,
}

impl Audio {
    fn write_samples(&mut self, samples: &[i32]) -> io::Result<()> {
        match self {
            Self::Caf(writer) => writer.write_samples(samples),
            Self::Omitted => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "this DAMF writer was opened for metadata only",
            )),
        }
    }

    fn finish(self) -> io::Result<u64> {
        match self {
            Self::Caf(writer) => writer.finish(),
            Self::Omitted => Ok(0),
        }
    }
}

impl DamfWriter {
    /// Creates `<dir>/<base>.atmos{,.metadata,.audio}` for `program`.
    pub fn create(
        dir: &Path,
        base: &str,
        program: &Program,
        sample_rate: u32,
        options: &DamfOptions,
    ) -> Result<Self, DamfError> {
        Self::create_files(dir, base, program, sample_rate, options, true)
    }

    /// Creates the DAMF header and metadata files with the same contents as
    /// a complete set. The audio file is left alone.
    pub fn create_metadata(
        dir: &Path,
        base: &str,
        program: &Program,
        sample_rate: u32,
        options: &DamfOptions,
    ) -> Result<Self, DamfError> {
        Self::create_files(dir, base, program, sample_rate, options, false)
    }

    fn create_files(
        dir: &Path,
        base: &str,
        program: &Program,
        sample_rate: u32,
        options: &DamfOptions,
        with_audio: bool,
    ) -> Result<Self, DamfError> {
        if !DAMF_FRAME_RATES.contains(&options.fps.as_str()) {
            return Err(DamfError::InvalidFps(options.fps.clone()));
        }
        if let Some(ch) = program.repeated_bed_channel() {
            return Err(DamfError::RepeatedBedChannel(ch));
        }
        let mut losses = LossLedger::default();
        if program.isf_objects > 0 {
            match options.isf {
                IsfPolicy::Error => {
                    return Err(DamfError::IsfNotRepresentable {
                        count: program.isf_objects,
                        isf_type: program.isf_type().unwrap_or("reserved type").to_string(),
                    });
                }
                IsfPolicy::Drop => {
                    for k in 0..program.isf_objects {
                        losses.note(LossKind::IsfDropped, k as u32, 0);
                    }
                }
            }
        }
        // Audio layout: bed channels (conformed or as coded), then objects.
        let coded_beds = program.bed_channels();
        let bed_layout = bed_layout(&coded_beds, options.bed_conform);
        let mut slots = Vec::with_capacity(program.elements());
        for (i, ch) in coded_beds.iter().enumerate() {
            let slot = bed_layout
                .iter()
                .position(|(_, c)| c == ch)
                .map_or(Slot::None, Slot::Channel);
            debug_assert!(
                matches!(slot, Slot::Channel(_)),
                "bed channel {i} has a slot"
            );
            slots.push(slot);
        }
        for _ in 0..program.isf_objects {
            slots.push(Slot::None);
        }
        for k in 0..program.dynamic_objects {
            slots.push(Slot::Channel(bed_layout.len() + k));
        }
        let channels = bed_layout.len() + program.dynamic_objects;

        let atmos_path = dir.join(format!("{base}.atmos"));
        let metadata_path = dir.join(format!("{base}.atmos.metadata"));
        let audio_path = dir.join(format!("{base}.atmos.audio"));

        let mut atmos = String::new();
        atmos.push_str(&format!("version: {DAMF_VERSION}\n"));
        atmos.push_str("presentations:\n");
        atmos.push_str("  - type: home\n");
        atmos.push_str("    simplified: false\n");
        atmos.push_str(&format!("    metadata: {base}.atmos.metadata\n"));
        atmos.push_str(&format!("    audio: {base}.atmos.audio\n"));
        atmos.push_str("    offset: 0.0\n");
        atmos.push_str(&format!("    fps: {}\n", options.fps));
        let bed_ids: Vec<String> = bed_layout.iter().map(|(id, _)| id.to_string()).collect();
        atmos.push_str(&format!(
            "    scBedConfiguration: [{}]\n",
            bed_ids.join(", ")
        ));
        atmos.push_str(&format!("    creationTool: {}\n", options.creation_tool));
        atmos.push_str(&format!(
            "    creationToolVersion: {}\n",
            options.creation_tool_version
        ));
        if let Some(w) = options.warp_mode {
            atmos.push_str(&format!("    warpMode: {}\n", w.damf_name()));
        }
        if let Some(trim) = &options.trim {
            atmos.push_str(&trim_mode_block(trim));
        }
        atmos.push_str("    bedInstances:\n");
        atmos.push_str("      - channels:\n");
        for (id, ch) in &bed_layout {
            atmos.push_str(&format!(
                "          - channel: {}
",
                damf_channel_name(*ch)
            ));
            atmos.push_str(&format!("            ID: {id}\n"));
        }
        atmos.push_str("    objects:\n");
        for k in 0..program.dynamic_objects {
            atmos.push_str(&format!("      - ID: {}\n", FIRST_OBJECT_ID + k as u32));
        }
        // a file of the set that cannot be made takes back the ones made
        // before it: the output must contain every file requested
        let mut made: Vec<&Path> = Vec::new();
        // and the error names the file that could not be made
        let files = (|| -> io::Result<_> {
            if with_audio {
                std::fs::write(&atmos_path, atmos).map_err(|e| crate::making(&atmos_path, e))?;
                made.push(&atmos_path);
            } else {
                let mut file = open_metadata_file(&atmos_path)?;
                made.push(&atmos_path);
                file.write_all(atmos.as_bytes())
                    .map_err(|e| crate::writing(&atmos_path, e))?;
            }
            let file = if with_audio {
                File::create(&metadata_path).map_err(|e| crate::making(&metadata_path, e))?
            } else {
                open_metadata_file(&metadata_path)?
            };
            let mut metadata = BufWriter::new(file);
            made.push(&metadata_path);
            writeln!(metadata, "sampleRate: {sample_rate}")?;
            writeln!(metadata, "events:")?;
            let audio = if with_audio {
                let writer = CafWriter::create(&audio_path, sample_rate, channels)
                    .map_err(|e| crate::making(&audio_path, e))?;
                Audio::Caf(writer)
            } else {
                Audio::Omitted
            };
            Ok((metadata, audio))
        })();
        let (metadata, audio) = match files {
            Ok(files) => files,
            Err(error) => {
                let lines: Vec<String> = made
                    .into_iter()
                    .filter_map(crate::remove_taken_back)
                    .collect();
                if lines.is_empty() {
                    return Err(error.into());
                }
                return Err(DamfError::NotTakenBack { error, lines });
            }
        };
        Ok(Self {
            audio,
            metadata,
            slots,
            channels,
            events: 0,
            ramps: BTreeMap::new(),
            frame: vec![0; channels],
            rows: Vec::new(),
            paths: [atmos_path, metadata_path, audio_path],
            losses,
            last_pos: BTreeMap::new(),
        })
    }

    /// Audio channels of the set.
    #[must_use]
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Paths named by the set, including its audio file reference.
    #[must_use]
    pub fn paths(&self) -> &[PathBuf; 3] {
        &self.paths
    }

    /// Paths opened by this writer.
    #[must_use]
    pub fn written_paths(&self) -> &[PathBuf] {
        &self.paths[..2 + usize::from(matches!(self.audio, Audio::Caf(_)))]
    }

    /// Writes one frame given the element samples in stream order (bed
    /// channels, ISF objects, dynamic objects); missing elements are silence.
    pub fn write_frame(&mut self, elements: &[i32]) -> io::Result<()> {
        self.frame.iter_mut().for_each(|v| *v = 0);
        for (i, &slot) in self.slots.iter().enumerate() {
            if let (Slot::Channel(c), Some(&v)) = (slot, elements.get(i)) {
                self.frame[c] = v;
            }
        }
        self.audio
            .write_samples(&self.frame)
            .map_err(|e| crate::writing(&self.paths[2], e))
    }

    /// Writes many frames: `rows` holds the element samples of each frame in
    /// stream order, `elements` of them per row.
    pub fn write_frames<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a [i32]>,
        elements: usize,
    ) -> io::Result<()> {
        // the channels of every row in one buffer, which is kept from call
        // to call; a channel no element is written to is silence
        self.rows.clear();
        for row in rows {
            let start = self.rows.len();
            self.rows.resize(start + self.channels, 0);
            for (i, &slot) in self.slots.iter().enumerate().take(elements) {
                if let (Slot::Channel(c), Some(&v)) = (slot, row.get(i)) {
                    self.rows[start + c] = v;
                }
            }
        }
        self.audio
            .write_samples(&self.rows)
            .map_err(|e| crate::writing(&self.paths[2], e))
    }

    /// Writes one event (full on the first occurrence of an element, changed
    /// fields only afterwards).
    pub fn push_event(&mut self, event: &Event) -> io::Result<()> {
        let ramp = match &event.state {
            ElementState::Bed(s) => s.ramp,
            ElementState::Object(s) => s.ramp,
        };
        let in_file = self.ramps.insert(event.id, ramp);
        let first = in_file.is_none();
        if let Some(&last) = self.last_pos.get(&event.id)
            && event.sample_pos < last
        {
            self.losses
                .note(LossKind::OutOfOrderWrittenAsIs, event.id, event.sample_pos);
        }
        self.last_pos.insert(event.id, event.sample_pos);
        let mut text = String::new();
        text.push_str(&format!("  - ID: {}\n", event.id));
        text.push_str(&format!("    samplePos: {}\n", event.sample_pos));
        match (&event.state, &event.previous) {
            (ElementState::Bed(s), prev) => {
                let p = match prev {
                    Some(ElementState::Bed(p)) if !first => Some(p),
                    _ => None,
                };
                bed_fields(&mut text, s, p, in_file);
            }
            (ElementState::Object(s), prev) => {
                if s.size_axes_differ() {
                    self.losses
                        .note(LossKind::SizeAxesCollapsed, event.id, event.sample_pos);
                }
                let p = match prev {
                    Some(ElementState::Object(p)) if !first => Some(p),
                    _ => None,
                };
                object_fields(&mut text, s, p, in_file);
            }
        }
        self.metadata
            .write_all(text.as_bytes())
            .map_err(|e| crate::writing(&self.paths[1], e))?;
        self.events += 1;
        Ok(())
    }

    /// Closes the files. A metadata-only writer reports zero audio frames.
    pub fn finish(mut self) -> io::Result<DamfSummary> {
        self.metadata
            .flush()
            .map_err(|e| crate::writing(&self.paths[1], e))?;
        let frames = self
            .audio
            .finish()
            .map_err(|e| crate::writing(&self.paths[2], e))?;
        Ok(DamfSummary {
            frames,
            events: self.events,
            channels: self.channels,
            losses: self.losses,
        })
    }
}

fn open_metadata_file(path: &Path) -> io::Result<File> {
    // Replace the name, rather than truncating its target. An existing
    // metadata name may be a link to the audio file of the set.
    // A file closed to writing, a directory, a pipe or a device stays.
    let cleared = match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => File::options()
            .write(true)
            .open(path)
            .and_then(|_| std::fs::remove_file(path)),
        Ok(m) if m.is_symlink() => std::fs::remove_file(path),
        Ok(_) => Err(io::Error::other(
            "the name is taken by something other than a file",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    };
    cleared
        .and_then(|()| File::create_new(path))
        .map_err(|e| crate::making(path, e))
}

fn gain_text(g: Gain) -> String {
    match g {
        Gain::Db(db) => db.to_string(),
        Gain::MinusInfinity => "-inf".to_string(),
    }
}

/// Formats a float the way DAMF files carry them (`1.0`, `0.25`, `-1`).
fn num(v: f32) -> String {
    if v == v.trunc() && v.abs() < 1e6 {
        format!("{v:.1}")
    } else {
        format!("{v}")
    }
}

fn pos_text(p: [f32; 3]) -> String {
    let c = |v: f32| {
        if v == v.trunc() {
            format!("{}", v as i32)
        } else {
            format!("{v}")
        }
    };
    format!("[{}, {}, {}]", c(p[0]), c(p[1]), c(p[2]))
}

macro_rules! field {
    ($text:expr, $prev:expr, $name:literal, $cur:expr, $old:expr, $fmt:expr) => {
        if $prev.is_none() || $cur != $old {
            $text.push_str(&format!(concat!("    ", $name, ": {}\n"), $fmt($cur)));
        }
    };
}

/// Writes `rampLength` where the ramp is not the one of the state before, or
/// not the one the file last gave the element. The two differ after a
/// restatement without timing, which sets the ramp of the state to 0 and is
/// no event, so nothing is written of it.
fn ramp_field(text: &mut String, ramp: u32, prev: Option<u32>, in_file: Option<u32>) {
    if prev != Some(ramp) || in_file != Some(ramp) {
        text.push_str(&format!("    rampLength: {ramp}\n"));
    }
}

fn bed_fields(text: &mut String, s: &BedState, prev: Option<&BedState>, in_file: Option<u32>) {
    let p = prev.cloned().unwrap_or_else(|| s.clone());
    field!(text, prev, "active", s.active, p.active, |v: bool| v);
    field!(text, prev, "importance", s.importance, p.importance, num);
    field!(text, prev, "gain", s.gain, p.gain, gain_text);
    ramp_field(text, s.ramp, prev.map(|p| p.ramp), in_file);
    field!(
        text,
        prev,
        "trimBypass",
        s.trim_bypass,
        p.trim_bypass,
        |v: bool| v
    );
    if prev.is_none() {
        text.push_str("    headTrackMode: undefined\n");
        text.push_str("    binauralRenderMode: off\n");
    }
}

fn object_fields(
    text: &mut String,
    s: &ObjectState,
    prev: Option<&ObjectState>,
    in_file: Option<u32>,
) {
    let p = prev.cloned().unwrap_or_else(|| s.clone());
    field!(text, prev, "active", s.active, p.active, |v: bool| v);
    field!(text, prev, "pos", s.pos, p.pos, pos_text);
    field!(text, prev, "snap", s.snap, p.snap, |v: bool| v);
    field!(
        text,
        prev,
        "elevation",
        s.elevation,
        p.elevation,
        |v: bool| v
    );
    field!(text, prev, "zones", s.zones, p.zones, zones_name);
    field!(text, prev, "size", s.uniform_size(), p.uniform_size(), num);
    field!(text, prev, "importance", s.importance, p.importance, num);
    field!(text, prev, "gain", s.gain, p.gain, gain_text);
    ramp_field(text, s.ramp, prev.map(|p| p.ramp), in_file);
    field!(
        text,
        prev,
        "trimBypass",
        s.trim_bypass,
        p.trim_bypass,
        |v: bool| v
    );
    if prev.is_none() {
        text.push_str("    dialog: -1\n");
        text.push_str("    music: -1\n");
    }
    field!(
        text,
        prev,
        "screenFactor",
        s.screen_factor,
        p.screen_factor,
        num
    );
    field!(
        text,
        prev,
        "depthFactor",
        s.depth_factor,
        p.depth_factor,
        num
    );
    if prev.is_none() {
        text.push_str("    headTrackMode: undefined\n");
        text.push_str("    binauralRenderMode: undefined\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(pos: [f32; 3], gain: Gain) -> ObjectState {
        ObjectState {
            active: true,
            pos,
            snap: false,
            elevation: true,
            zones: 0,
            size: [0.0; 3],
            importance: 1.0,
            gain,
            ramp: 1536,
            trim_bypass: false,
            screen_factor: 0.0,
            depth_factor: 0.25,
        }
    }

    /// The warp mode goes where the Conversion Tool writes it, and a set not
    /// asked to carry one stays what it was, byte for byte.
    #[test]
    fn the_warp_mode_is_written_only_when_asked_for() {
        let dir = std::env::temp_dir().join(format!("oadec-damf-warp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let header = |warp| {
            let options = DamfOptions {
                warp_mode: warp,
                ..DamfOptions::default()
            };
            let w = DamfWriter::create(&dir, "w", &program, 48_000, &options).unwrap();
            let text = std::fs::read_to_string(dir.join("w.atmos")).unwrap();
            w.finish().unwrap();
            text
        };
        let plain = header(None);
        assert!(!plain.contains("warpMode"), "{plain}");
        let normal = header(Some(WarpMode::Normal));
        assert!(
            normal.contains(&format!(
                "creationToolVersion: {}\n    warpMode: normal\n    bedInstances:",
                env!("CARGO_PKG_VERSION")
            )),
            "{normal}"
        );
        assert_eq!(
            normal.replace("    warpMode: normal\n", ""),
            plain,
            "nothing else moves"
        );
        assert!(header(Some(WarpMode::LoRo)).contains("    warpMode: LoRo\n"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// DAMF has one `size`: the width is written, axes that differ are
    /// counted, and a depth- or height-only change writes no line.
    #[test]
    fn size_is_written_from_the_width_and_axes_that_differ_are_counted() {
        use crate::loss::LossKind;
        let dir = std::env::temp_dir().join(format!("oadec-damf-size-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let mut w =
            DamfWriter::create(&dir, "t", &program, 48000, &DamfOptions::default()).unwrap();
        let mut first = object([-1.0, 1.0, 0.0], Gain::Db(0));
        first.size = [0.2, 0.5, 0.8];
        let mut second = first.clone();
        second.size = [0.2, 0.9, 0.8];
        w.push_event(&Event {
            id: 10,
            sample_pos: 0,
            state: ElementState::Object(first.clone()),
            previous: None,
        })
        .unwrap();
        w.push_event(&Event {
            id: 10,
            sample_pos: 1536,
            state: ElementState::Object(second),
            previous: Some(ElementState::Object(first)),
        })
        .unwrap();
        let summary = w.finish().unwrap();
        assert_eq!(summary.losses.count(LossKind::SizeAxesCollapsed), 2);
        let md = std::fs::read_to_string(dir.join("t.atmos.metadata")).unwrap();
        assert!(md.contains("    size: 0.2\n"), "{md}");
        let delta = md.rsplit("  - ID: 10\n").next().unwrap();
        assert_eq!(
            delta, "    samplePos: 1536\n",
            "a depth-only change writes nothing"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file of the set that cannot be made takes back the ones made before
    /// it, and touches no file it did not make: the audio file's place is a
    /// directory here, and the `.atmos` and metadata files go; with the
    /// metadata's place taken, the `.atmos` file goes and the audio file of
    /// another run, there before, stays. The error names the file that
    /// could not be made.
    #[test]
    fn a_set_that_cannot_be_made_leaves_none_of_its_files() {
        let dir = std::env::temp_dir().join(format!("oadec-damf-unmade-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("t.atmos.audio")).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let names = |dir: &Path| {
            let mut n: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            n.sort();
            n
        };
        let made = DamfWriter::create(&dir, "t", &program, 48000, &DamfOptions::default());
        let Err(DamfError::Io(e)) = made else {
            panic!("the audio file cannot be made")
        };
        let named = dir.join("t.atmos.audio").display().to_string();
        assert!(e.to_string().contains(&named), "{e}");
        assert_eq!(names(&dir), ["t.atmos.audio"]);
        std::fs::remove_dir(dir.join("t.atmos.audio")).unwrap();
        std::fs::create_dir(dir.join("u.atmos.metadata")).unwrap();
        std::fs::write(dir.join("u.atmos.audio"), b"another run's").unwrap();
        let made = DamfWriter::create(&dir, "u", &program, 48000, &DamfOptions::default());
        let Err(e) = made else {
            panic!("the metadata file cannot be made")
        };
        let named = dir.join("u.atmos.metadata").display().to_string();
        assert!(e.to_string().contains(&named), "{e}");
        assert_eq!(names(&dir), ["u.atmos.audio", "u.atmos.metadata"]);
        assert_eq!(
            std::fs::read(dir.join("u.atmos.audio")).unwrap(),
            b"another run's"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file of the set made before the one that cannot be made, and that
    /// cannot be taken back, is handed over with the error, a line for
    /// each such file in the order they were made; the error is written as
    /// the one of a set whose files all went. Held open here without
    /// letting it be deleted, which only Windows refuses a removal for.
    #[cfg(windows)]
    #[test]
    fn r12_p5_a_set_half_made_hands_over_what_it_could_not_take_back() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = std::env::temp_dir().join(format!("oadec-damf-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("t.atmos.audio")).unwrap();
        let hold = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, b"").unwrap();
            let file = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0x1 | 0x2)
                .open(&path)
                .unwrap();
            (path, file)
        };
        let held = [hold("t.atmos"), hold("t.atmos.metadata")];
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let Err(made) = DamfWriter::create(&dir, "t", &program, 48000, &DamfOptions::default())
        else {
            panic!("the audio file cannot be made")
        };
        let DamfError::NotTakenBack { error, lines } = &made else {
            panic!("nor the others taken back: {made}")
        };
        let named = dir.join("t.atmos.audio").display().to_string();
        assert!(error.to_string().contains(&named), "{error}");
        assert_eq!(made.to_string(), error.to_string());
        assert_eq!(lines.len(), 2, "{lines:?}");
        for (line, (path, _)) in lines.iter().zip(&held) {
            let want = format!(
                "warning: {} could not be taken back after the failed write: ",
                path.display()
            );
            assert!(line.starts_with(&want), "{line}");
        }
        drop(held);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The `.atmos` header carries the frame rate verbatim; only the rates the
    /// Dolby tools list are accepted, so a typo cannot reach the encoder.
    #[test]
    fn fps_is_written_verbatim_and_validated() {
        let dir = std::env::temp_dir().join(format!("oadec-damf-fps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let options = DamfOptions {
            fps: "23.976".to_string(),
            ..DamfOptions::default()
        };
        let w = DamfWriter::create(&dir, "t", &program, 48000, &options).unwrap();
        w.finish().unwrap();
        let atmos = std::fs::read_to_string(dir.join("t.atmos")).unwrap();
        assert!(atmos.contains("    fps: 23.976\n"), "{atmos}");
        let bad = DamfOptions {
            fps: "24.5".to_string(),
            ..DamfOptions::default()
        };
        let refused = DamfWriter::create(&dir, "u", &program, 48000, &bad);
        assert!(
            matches!(refused, Err(DamfError::InvalidFps(ref f)) if f == "24.5"),
            "{refused:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The metadata file is streamed, so an event that arrives earlier than
    /// the previous one of its element is written where it came and declared.
    #[test]
    fn out_of_order_events_are_written_as_delivered_and_counted() {
        use crate::loss::LossKind;
        let dir = std::env::temp_dir().join(format!("oadec-damf-order-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 1,
        };
        let mut w =
            DamfWriter::create(&dir, "t", &program, 48000, &DamfOptions::default()).unwrap();
        for pos in [0u64, 48_000, 24_000] {
            w.push_event(&Event {
                id: 10,
                sample_pos: pos,
                state: ElementState::Object(object([-1.0, 1.0, 0.0], Gain::Db(0))),
                previous: None,
            })
            .unwrap();
        }
        let summary = w.finish().unwrap();
        assert_eq!(summary.losses.count(LossKind::OutOfOrderWrittenAsIs), 1);
        assert_eq!(
            summary.losses.examples(LossKind::OutOfOrderWrittenAsIs),
            &[(10, 24_000)]
        );
        assert!(summary.losses.declared_loss());
        let md = std::fs::read_to_string(dir.join("t.atmos.metadata")).unwrap();
        let order: Vec<&str> = md
            .lines()
            .filter_map(|l| l.strip_prefix("    samplePos: "))
            .collect();
        assert_eq!(order, ["0", "48000", "24000"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// DAMF has no ISF element either: refused by default, dropped and counted
    /// on request.
    #[test]
    fn isf_elements_are_refused_by_default_and_dropped_on_request() {
        use crate::loss::LossKind;
        use crate::program::IsfPolicy;
        let dir = std::env::temp_dir().join(format!("oadec-damf-isf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: Some(1),
            isf_objects: 8,
            dynamic_objects: 1,
        };
        let refused = DamfWriter::create(&dir, "t", &program, 48000, &DamfOptions::default());
        assert!(
            matches!(
                refused,
                Err(DamfError::IsfNotRepresentable { count: 8, ref isf_type }) if isf_type == "SR5.3.0.0"
            ),
            "{refused:?}"
        );
        let options = DamfOptions {
            isf: IsfPolicy::Drop,
            ..DamfOptions::default()
        };
        let mut w = DamfWriter::create(&dir, "t", &program, 48000, &options).unwrap();
        assert_eq!(w.channels(), 11, "ten bed tracks and one dynamic object");
        w.write_frame(&[0; 10]).unwrap();
        let summary = w.finish().unwrap();
        assert_eq!(summary.losses.count(LossKind::IsfDropped), 8);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_the_three_files_with_a_conformed_bed() {
        let dir = std::env::temp_dir().join(format!("oadec-damf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            beds: vec![vec![BedChannel::LFE]],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 2,
        };
        let mut w =
            DamfWriter::create(&dir, "t", &program, 48000, &DamfOptions::default()).unwrap();
        assert_eq!(w.channels(), 12);
        // element order: LFE, obj1, obj2
        w.write_frame(&[7, 8, 9]).unwrap();
        let rows = [[1i32, 2, 3], [4, 5, 6]];
        w.write_frames(rows.iter().map(|r| &r[..]), 3).unwrap();
        w.push_event(&Event {
            id: 3,
            sample_pos: 0,
            state: ElementState::Bed(BedState {
                active: true,
                importance: 1.0,
                gain: Gain::Db(0),
                ramp: 32,
                trim_bypass: false,
            }),
            previous: None,
        })
        .unwrap();
        let first = object([-1.0, 1.0, 0.0], Gain::Db(0));
        w.push_event(&Event {
            id: 10,
            sample_pos: 0,
            state: ElementState::Object(first.clone()),
            previous: None,
        })
        .unwrap();
        let second = object([0.5, 1.0, 0.0], Gain::Db(-3));
        w.push_event(&Event {
            id: 10,
            sample_pos: 1536,
            state: ElementState::Object(second),
            previous: Some(ElementState::Object(first)),
        })
        .unwrap();
        let summary = w.finish().unwrap();
        assert_eq!(summary.frames, 3);
        assert_eq!(summary.events, 3);

        let atmos = std::fs::read_to_string(dir.join("t.atmos")).unwrap();
        assert!(atmos.starts_with("version: 0.5.1\npresentations:\n  - type: home\n"));
        assert!(atmos.contains(
            "          - channel: LFE
            ID: 3
"
        ));
        assert!(atmos.contains(
            "          - channel: Lts
            ID: 8
"
        ));
        assert!(atmos.contains("          - channel: LFE\n            ID: 3\n"));
        assert!(atmos.contains("    objects:\n      - ID: 10\n      - ID: 11\n"));

        let md = std::fs::read_to_string(dir.join("t.atmos.metadata")).unwrap();
        assert!(md.starts_with(
            "sampleRate: 48000\nevents:\n  - ID: 3\n    samplePos: 0\n    active: true\n"
        ));
        assert!(md.contains("    binauralRenderMode: off\n  - ID: 10\n    samplePos: 0\n    active: true\n    pos: [-1, 1, 0]\n"));
        let diff = md.rsplit("  - ID: 10\n").next().unwrap();
        assert_eq!(
            diff,
            "    samplePos: 1536\n    pos: [0.5, 1, 0]\n    gain: -3\n"
        );

        let audio = std::fs::read(dir.join("t.atmos.audio")).unwrap();
        // first frame: slot 3 (LFE) = 7, slots 10/11 = 8/9, everything else silent
        let data = &audio[68..];
        let sample =
            |i: usize| i32::from_be_bytes([data[i * 3], data[i * 3 + 1], data[i * 3 + 2], 0]) >> 8;
        assert_eq!(sample(3), 7);
        assert_eq!(sample(10), 8);
        assert_eq!(sample(11), 9);
        assert_eq!(sample(0), 0);
        assert_eq!(sample(12 + 3), 1);
        assert_eq!(sample(24 + 11), 6);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The order Dolby's encoder takes the channels of a bed in, by the
    /// names DAMF gives them ("SMPTE/ITU order" in its message; round 8,
    /// M9.23: L R C LFE Lss Rss Lrs Rrs Lfh Rfh Lts Rts Lrh Rrh Lw Rw), with
    /// LFE2 last, where tables 12 and 13 and the parser put it (not
    /// measured). Written here apart from the code's own list.
    const DOLBY_BED_ORDER: [BedChannel; 17] = [
        BedChannel::L,
        BedChannel::R,
        BedChannel::C,
        BedChannel::LFE,
        BedChannel::Ls,
        BedChannel::Rs,
        BedChannel::Lb,
        BedChannel::Rb,
        BedChannel::Tfl,
        BedChannel::Tfr,
        BedChannel::Tsl,
        BedChannel::Tsr,
        BedChannel::Tbl,
        BedChannel::Tbr,
        BedChannel::Lw,
        BedChannel::Rw,
        BedChannel::LFE2,
    ];

    /// Every bed of table 12 (`bed_channel_assignment[]`, ten bits) and of
    /// table 13 (`nonstd_bed_channel_assignment[]`, seventeen bits).
    fn every_bed() -> impl Iterator<Item = Vec<BedChannel>> {
        (0..1u16 << 10)
            .map(BedChannel::from_standard)
            .chain((0..1u32 << 17).map(BedChannel::from_non_standard))
    }

    fn channels_of(layout: &[(u32, BedChannel)]) -> Vec<BedChannel> {
        layout
            .iter()
            .map(|&(id, ch)| {
                assert_eq!(id, bed_channel_id(ch), "{ch:?}");
                ch
            })
            .collect()
    }

    /// Round 8, M9.23: Dolby's encoder refused a conformed 16-channel bed
    /// written with the ten of 7.1.2 first (Lts and Rts before Lfh and
    /// Rfh) as "Bed channels not in SMPTE/ITU order", and took the same bed
    /// in its coded order. A conformed bed is written in that order: the
    /// header names the channels in it, with the ids they always had, and
    /// each channel's audio is in its column.
    #[test]
    fn a_conformed_bed_is_written_in_the_order_dolby_takes() {
        let dir = std::env::temp_dir().join(format!("oadec-damf-bed-order-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = Program {
            // table 12 bits 0 to 8: L/R, C, LFE, Ls/Rs, Lb/Rb, Tfl/Tfr,
            // Tsl/Tsr, Tbl/Tbr, Lw/Rw
            beds: vec![BedChannel::from_standard(0x1ff)],
            isf_index: None,
            isf_objects: 0,
            dynamic_objects: 0,
        };
        let mut w =
            DamfWriter::create(&dir, "t", &program, 48000, &DamfOptions::default()).unwrap();
        assert_eq!(w.channels(), 16);
        let frame: Vec<i32> = (1..=16).collect();
        w.write_frame(&frame).unwrap();
        w.finish().unwrap();

        let atmos = std::fs::read_to_string(dir.join("t.atmos")).unwrap();
        assert!(
            atmos.contains(
                "    scBedConfiguration: [0, 1, 2, 3, 4, 5, 6, 7, 130, 131, 8, 9, 132, 133, 134, 135]
"
            ),
            "{atmos}"
        );
        let names: Vec<&str> = atmos
            .lines()
            .filter_map(|l| l.strip_prefix("          - channel: "))
            .collect();
        assert_eq!(
            names,
            [
                "L", "R", "C", "LFE", "Lss", "Rss", "Lrs", "Rrs", "Lfh", "Rfh", "Lts", "Rts",
                "Lrh", "Rrh", "Lw", "Rw"
            ]
        );
        // the coded order is that order: element k is in column k
        let audio = std::fs::read(dir.join("t.atmos.audio")).unwrap();
        let data = &audio[68..];
        let sample =
            |i: usize| i32::from_be_bytes([data[i * 3], data[i * 3 + 1], data[i * 3 + 2], 0]) >> 8;
        for (k, want) in frame.iter().enumerate() {
            assert_eq!(sample(k), *want, "column {k}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every conformed bed, of either table, is the ten of 7.1.2 and every
    /// other channel coded, once, in Dolby's order.
    #[test]
    fn every_conformed_bed_is_in_the_order_dolby_takes() {
        let rank = |ch: &BedChannel| DOLBY_BED_ORDER.iter().position(|c| c == ch).unwrap();
        for coded in every_bed() {
            let layout = channels_of(&bed_layout(&coded, true));
            let mut want: Vec<BedChannel> = STANDARD_BED.to_vec();
            want.extend(coded.iter().filter(|ch| !STANDARD_BED.contains(ch)));
            want.sort_by_key(rank);
            assert_eq!(layout, want, "{coded:?}");
        }
    }

    /// What does not change (round 8, M9.23 fix): a bed without Lfh and Rfh
    /// (Tfl, Tfr) is laid out as before, the ten of 7.1.2 and then the
    /// other coded channels as coded, so a bed of 7.1.2 or less is the ten
    /// of 7.1.2 alone; and a bed not conformed is the coded bed.
    #[test]
    fn a_bed_without_front_heights_is_laid_out_as_before() {
        for coded in every_bed() {
            assert_eq!(channels_of(&bed_layout(&coded, false)), coded);
            if coded.contains(&BedChannel::Tfl) || coded.contains(&BedChannel::Tfr) {
                continue;
            }
            let mut before: Vec<BedChannel> = STANDARD_BED.to_vec();
            before.extend(coded.iter().filter(|ch| !STANDARD_BED.contains(ch)));
            let layout = channels_of(&bed_layout(&coded, true));
            assert_eq!(layout, before, "{coded:?}");
            if coded.iter().all(|ch| STANDARD_BED.contains(ch)) {
                assert_eq!(layout, STANDARD_BED, "{coded:?}");
            }
        }
    }
}
